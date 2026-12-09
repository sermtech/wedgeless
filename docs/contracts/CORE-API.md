# CORE-API: the Wedgeless engine, its clients and its wire formats

Status: APPROVED by the owner 2026-11-26 (DRAFT 3, after two independent reviews). Change this file
first, then code. Sources: docs/PLAN.md, docs/PLAN-POC.md, interviews/iem-over-wifi.md, interviews/worship-playback.md.
Related: SONG-PACKAGE.md (songs, library groups, setlists, timing), ROUTING.md (device, patch, house delay), MIDI.md.

## 1. Processes, ports, pages, storage

- One process, `wedgeless` (Rust): the audio engine and an HTTPS server on port 8843 plus a plain HTTP door on 8842
  (change log, section 11; never 8765). It is the only
  process that touches the audio device.
- Pages: `/` phone app (musician and leader), `/desk` desktop app (engineer; a web page in a browser on the PC).
- Sockets: `/ws` control (JSON text frames); `/audio?ticket=<t>` audio (binary frames, one phone mix per socket;
  the ticket comes from `audio.ticket` over `/ws`). P3b may add WebRTC data channels for audio, signalled over
  `/ws`; the packet format (section 6) stays the same.
- TLS: during the PoC a certificate from a local CA installed on the test phones, issued for the PC's host name and its
  LAN address; the setup guide gives the PC a fixed address on the stage router (DHCP reservation). A real domain later.
- Audio inside the engine: 48 kHz, float32, engine block 128 frames (2.667 ms).
- Saved state (`<data>/state.json`, written on every change, atomically): musicians and roles, every mix, "Me"
  sources, safety settings, `ears_faded`, PIN hashes and live tokens, stage lock, the patch (ROUTING.md: device and
  house delay), every input strip and the effect settings, the group house levels, the MIDI ports and map, the library
  path. After a restart everything comes back as saved; if `ears_faded` was on it stays on.
  `<data>` is `%LOCALAPPDATA%/Wedgeless` on Windows and `~/Library/Application Support/Wedgeless` on macOS.

## 2. Roles, sign-in and permissions

| Role | Who | May |
|---|---|---|
| musician | a phone joined to a musician entry | read its own mix and the global state; change ONLY its own mix (sends, mutes, pans, master, tone, "Me" sources, buffer) |
| leader | a joined musician whose entry the engineer marked leader, after `pin {role: "leader"}` | musician rights + everything in 5.2 |
| engineer | `/desk` loaded from the PC itself (peer 127.0.0.1 or ::1 AND `Origin` = this server's own origin), or any client after `pin {role: "engineer"}` | everything |

- PINs: 6 digits, set on the desk, stored as hashes. A role whose PIN is not set cannot be gained remotely. Five wrong
  PINs from one address lock that address out of `pin` for 5 minutes (`pin_locked`).
- `join` returns a musician `token` (random, 128 bits); a correct PIN returns one that also carries the role.
  `hello {token}` restores the musician and role after a reconnect. A `join` with that musician's token TAKES OVER
  the seat (the old socket is closed); a `join` without it while the seat is held returns `busy`.
- The server drops a socket that sent no `ping` for 6 s and frees its seat; the engineer can also `musician.release`.
- Tokens are revoked when a PIN changes, and a musician's tokens when its role changes or it is removed.
- In v1 anyone on the band WiFi may join a FREE musician entry: the WiFi password is the gate (documented in setup).
- Stage lock (engineer): while on, every message in 5.2 from a leader or from MIDI input returns `stage_locked`
  (MIDI errors go to the desk as an `alert`); the engineer is never locked out; musician mix messages still work.
- Conflicts: the last accepted command wins; every `transport` push names who sent it (`by`).
- Playback never stops because a client disconnects.

## 3. Envelope (`/ws`)

- Client to server: `{"v": 1, "type": "<name>", "id": <int, optional>, ...fields}`.
- Reply to a command with an id: `{"v":1,"type":"ok","re":<id>, ...result fields}` or
  `{"v":1,"type":"error","re":<id or null>,"code":"<code>","message":"<text>", ...}`.
- Server pushes (no id): `welcome`, `state`, `delta`, `transport`, `stats` (engineer only), `alert`, `pong`.
- Versions: the server accepts protocol `v` and `v - 1`; unknown FIELDS are ignored; an unknown TYPE gets
  `unknown_type` and the connection stays open (never break on Sunday, docs/research/ux/08).
- Levels are dB (float; silence is null); positions are samples at 48 kHz (integer); times are milliseconds.

Error codes: `bad_message`, `unknown_type`, `version_unsupported`, `not_allowed`, `stage_locked`, `not_found`,
`unknown_source`, `out_of_range`, `needs_confirm`, `busy`, `not_playing`, `password_wrong`, `device_error` (with `reason`: `lost`,
`rate`, `mismatch`, `open_failed`), `pin_wrong`, `pin_locked`, `pin_not_set`, `needs_review`.

## 4. Sources

| Id | Meaning |
|---|---|
| `in:<n>` | device input n (1-based) after its input strip; a stereo pair is addressed by its first channel |
| `grp:<id>` | a library stem group (SONG-PACKAGE.md section 2). In a musician's mix, on a `monitor` output and soloed: every stem of the group, BEFORE the house level and mute. On a `house` output (and in the `house` sum): its stems with `house: true`, AFTER the house level and mute (section 11, 2026-11-30) |
| `click`, `guide` | the song's click and guide stems, plus the synthesised count-in on `click` |
| `fx:reverb`, `fx:delay` | the shared effect returns |
| `mix:<musician_id>` | that musician's whole mix (after its phone bus: tone, master, limiter); outputs only |
| `solo` | the engineer's listen bus (`solo.set`); outputs only |

## 5. Messages

### 5.1 Phone (musician; a leader also has 5.2)

| Type | Fields | Reply / notes |
|---|---|---|
| `hello` | `client: {app, version, ua}, token?` | `welcome` |
| `ping` | `t_client` (ms, the client's clock) | `pong {t_client, t_server_us}`; the phone sends one every 2 s and keeps the clock offset from the lowest round trip of the last 10 |
| `join` | `musician_id, token?, password?` (band password, section 11) | `ok {token}` then `state`; `busy` if the seat is held and no token; during "fade all ears" the phone stays silent |
| `pin` | `role` (`leader`, `engineer`), `pin` | `ok {token}`, `pin_wrong`, `pin_locked` |
| `leave` | (none) | `ok {}`; frees the seat at once, the socket stays open and not joined (section 11, 2026-11-27 wave 1) |
| `rtc.offer` | `sdp` | `ok {sdp}`: audio over a WebRTC data channel instead of `/audio` (section 11, 2026-11-28) |
| `audio.ticket` | - | `ok {ticket}` (single use, 30 s, bound to this musician) for `/audio` |
| `set_send` | `source, db` (null..+10) | own mix; reply `applied_db` (every mix reply carries the applied value) |
| `set_mute` | `source, on` | own mix |
| `set_pan` | `source, pos` (-1..1) | own mix |
| `set_master` | `db` (null..0) | own mix; applied BEFORE the limiter, which holds the ceiling; reply `applied_db` |
| `set_me` | `sources` (list) | the sources "More me" raises; a new musician starts with none |
| `more_me` | `step` (+1 or -1) | "Me" sources +2 dB and every other send -1 dB per step, inside each range; `not_found` when no "Me" sources are set |
| `set_tone` | `tone` (`warmer`, `natural`, `brighter`) | tilt -3 / 0 / +3 dB on the phone bus EQ |
| `set_buffer` | `mode` (`safer`, `balanced`, `faster`) | the phone's jitter buffer target |
| `stats` | `buffer_ms, target_ms, underruns, late, lost, played, rtt_ms, output_latency_ms, latency_ms` | every 1 s; output_latency_ms is the browser's estimate, marked unreliable; latency_ms is the phone's own ear delay (section 11, 2026-11-27 wave 3) |

### 5.2 Leader (stage control; all of it obeys the stage lock)

| Type | Fields | Notes |
|---|---|---|
| `transport.play` | `from_section?` | plays the current setlist item (or the song set by `transport.cue`) with its count-in; `busy` while playing |
| `transport.cue` | `song_id, from_section?` | stopped only (else `busy`): sets what play starts |
| `transport.stop` | `when` (`now`, `bar`, `section_end`, `fade`), `fade_ms?` (500..15000; absent = `player.fade_ms`) | ramps out over 50 ms starting at that point; `fade` fades every stem of the song over its own length instead (section 11 2026-11-27 wave 2, 2026-11-30) |
| `transport.unfade` | - | the tracks fading out come back to full in 500 ms from the gain reached, then the song plays on; not fading: `not_playing` (11, 2026-11-30) |
| `transport.click` | `on, bpm?` (20..300), `beats?` (2..12) | the click on its own: `on: true` starts it when the transport is stopped (else `busy`) and changes the running click from its next beat; `on: false` stops it; every form of `transport.stop` ends it (11, 2026-11-30 player phase 3) |
| `transport.jump` | `section_id, at` (`bar`, `beat`, `now`) | playing only (else `not_playing`); splice rules in SONG-PACKAGE.md section 4 |
| `transport.loop` | `section_id, on` | playing only; repeats the section until off |
| `transport.vamp` | `on` | playing only; repeats the current section; `on: false` = exit at its end |
| `setlist.select` | `setlist_id, index` (0-based) | while playing it only sets the NEXT item; never cuts the song |
| `setlist.next`, `setlist.prev` | - | same rule |
| `tracks.set_group_level` | `group, db` (null..+6) | the house level of a stem group |
| `tracks.set_group_mute` | `group, on` (bool) | silent in the house, the level kept (section 11, 2026-11-30) |

### 5.3 Engineer (desk)

| Type | Fields |
|---|---|
| `mix.set_send`, `mix.set_mute`, `mix.set_pan`, `mix.set_master`, `mix.set_me` | as 5.1 plus `musician_id` |
| `strip.set` | `input, module_id, param, value` (wl-dsp names, section 7) |
| `strip.activity` | `input, module_id, on` |
| `fx.set` | `fx` (`reverb`, `delay`), `param, value` |
| `routing.set` | `patch` (ROUTING.md); may return `needs_confirm {token, outputs}` |
| `routing.confirm` | `token` (single use, 60 s, valid only for the exact patch it was issued for) |
| `safety.set` | `musician_id?` (absent = the default for new musicians), `ceiling_db?` (-12..0, the limiter's range), `safe_start_db?` (-40..0), `fade_in_ms?` (500..10000) |
| `house.set_delay` | `ms` (0..100) |
| `fade_all_ears` / `unfade_all_ears` | - (section 8) |
| `solo.set` | `source, musician_id, on`: the source as heard in that musician's mix (after-fader); `musician_id: null` = the source before any mix; `house` = the stereo house sum (section 11, 2026-11-27 wave 2). The `solo` bus only; never changes a phone |
| `stage.lock` | `on` |
| `musician.add` | `name, role?` -> `ok {musician_id}` |
| `musician.rename` / `.remove` / `.set_role` / `.release` | `musician_id, name? / role?` |
| `pins.set` | `leader_pin?, engineer_pin?` |
| `device.select` | `device` (ROUTING.md section 1); it writes `patch.device`, the one place the device lives |
| `song.import` | `path` (a folder or ZIP on the PC) -> `ok {song, warnings}`: a draft song (SONG-PACKAGE.md section 1) |
| `song.save` | `song` (SONG-PACKAGE.md); `needs_review` while any stem has no role |
| `song.delete` | `song_id` -> `ok {setlists}`; `busy` while it plays or is in the loaded setlist (section 11, 2026-11-27) |
| `library.browse` | `path?` -> `ok {path, parent, entries}`: folders and ZIPs inside the import roots (section 11, 2026-11-27) |
| `setlist.save` / `setlist.delete` | `setlist` (SONG-PACKAGE.md section 5) / `setlist_id` |
| `library.set_path` | `path`; `not_found` if it does not exist |
| `library.set_groups` | `groups` (SONG-PACKAGE.md section 2; an id in use cannot be removed: `busy`) |
| `midi.set` | `in_port?, out_port?, map?` (MIDI.md); `not_found` for an unknown port |
| `settings.set {player}` | `player: {fade_ms?, cues?}`: `fade_ms` (500..15000) the show's fade length, `cues: {on, pack, db}` the spoken cues (`pack` a folder name under `<library>/cues/`, `db` null..0). Each field a message leaves out stays as it is, and both are saved; `state` (engineer, leader) carries them (section 11, 2026-11-30) |

### 5.4 Server pushes

- `welcome`: `{server_version, protocol: 1, musicians: [{id, name, role, joined}], role, musician_id}` (role and
  musician restored from a token, else `null`).
- `state`: `{musician: {id, name, role}?, mix?: Mix, transport: Transport, setlist: {id, index, items}, ears_faded,
  stage_locked, device: {ok, reason}}`; the leader's and the engineer's add `player: {fade_ms, cues: {on, pack, db}}`
  (section 11, 2026-11-30), and `cue_packs: [name]` (section 11, 2026-11-30 player phase 5: the desk's select). The
  engineer's `state` adds `mixes` (`{<musician_id>: Mix}`),
  `strips` (`{<in>: chain document}`, section 7), `fx` (`{reverb: {flavor, params}, delay: {flavor, params}}`),
  `group_levels` (`{<group>: db}`), `patch` (ROUTING.md), `safety` (`{default: S, <musician_id>: S}` with
  `S = {ceiling_db, safe_start_db, fade_in_ms}`), `musicians` (`[{id, name, role, joined}]`), `midi`, `library_path`.
  `Mix` = `{sends: {<source>: {db, mute, pan}}, me: [sources], master_db, tone, ceiling_db, buffer}`;
  `Transport` = the fields of the `transport` push below.
- `delta`: `{seq, changes: [{path: [keys into state], value}]}`; `seq` rises by 1 per socket; a client that sees a
  gap sends `hello` again and gets a fresh `state`.
- `transport`: `{state, song_id, setlist_id, index, position, section_id, bar, beat, pending, by}`; `state` is
  `stopped`, `count_in`, `playing`, `looping`, `vamping`; `pending` is the queued jump / stop / next item; sent on
  every change and 4 times a second while playing. While only the click runs `state` is `click`, `click` is
  `{bpm, beats}` and `bar` / `beat` are the click's own grid's (section 11, 2026-11-30 player phase 3).
- `stats` (engineer): per phone `{musician_id, buffer_ms, underruns, lost, rtt_ms, output_latency_ms, last_seen}`.
- `alert`: `{level: info|warn|danger, text}` (for example "device lost", "click is patched to the house on out 9").

## 6. Audio packet (`/audio`, one binary frame per packet; all integers little-endian)

| Offset | Size | Field |
|---|---|---|
| 0 | 1 | version = 1 |
| 1 | 1 | flags: bit0 silence (no PCM follows), bit1 fade active (the UI shows it), bit2 discontinuity (a device restart or a resync: the phone drops its buffered audio and refills to its target; never a jump, a repeat or a song start: the stream goes on, section 11, 2026-11-30) |
| 2 | 2 | frames, u16 (128) |
| 4 | 4 | sequence number, u32, +1 per packet, wraps |
| 8 | 8 | capture time, u64, microseconds on the server's monotonic clock (the same clock as `t_server_us`) |
| 16 | frames x 4 | PCM s16, stereo interleaved (512 bytes for 128 frames); absent when bit0 is set |

A packet is 528 bytes (16 when silent); 375 per second; 1.58 Mbit/s of payload per phone. The phone's latency
estimate is (its play time converted to the server clock) - capture time.

## 7. Processing (wl-dsp, `engine/crates/wl-dsp`)

wl-dsp is the effect chain and the eight effects below.

- Input strip: a wl-dsp chain document, schema 1 (the shape of fixtures/chain-valid.json), with
  these instance ids in this order: `trim` (type trim), `cut` (cut), `gate` (gate), `eq` (eq), `comp` (compressor),
  as in that fixture. Param names, ranges and units come from the module descriptors (each module's `params()` in wl-dsp;
  "label, unit, scale, decimals, group, labels, depends"). One strip per input, shared by every mix.
- Phone bus (one per musician; also feeds a `mix:<id>` monitor output): `eq` (tone tilt), then the master gain, then
  `limiter` with `ceiling_db` = that musician's ceiling (limiter range -12..0 dB).
- Effects: one `reverb` (flavors room, hall, plate) and one `delay` (clean, tape) from wl-dsp; each input
  strip has one send level into each (shared); each musician has one return level for each.

## 8. Hearing safety (defaults are our assumption; the engineer changes them)

| Setting | Default |
|---|---|
| Ceiling, per musician (limiter on the phone bus and on its monitor output) | -6 dBFS |
| Safe start: on join, reconnect, unfade, and after a device restart, the master starts this far below its saved value | -20 dB |
| Fade-in from the safe start to the saved value | 4000 ms |
| Fade all ears: every phone mix and monitor output to silence | 1000 ms |
| "More me" step | Me +2 dB, every other send -1 dB |
| House delay for stem groups on house outputs (ROUTING.md) | 8 ms |

- "Fade all ears" is a latched state (`ears_faded`): phones that join or reconnect while it is on stay silent;
  `unfade_all_ears` brings every mix back through safe start and fade-in.
- After a device restart every mix and monitor output goes through safe start and fade-in; so does a monitor output
  each time it is patched (section 11, 2026-11-27).
- A phone whose audio stops for 1 s while it listens says so and, when the audio comes back, ramps its own output
  through safe start and fade-in (section 11, 2026-11-27 wave 3).

## 9. Example payloads

```json
{"v":1,"type":"hello","id":1,"client":{"app":"phone","version":"0.1.0","ua":"Brave iOS"},"token":null}
{"v":1,"type":"welcome","server_version":"0.1.0","protocol":1,"role":null,"musician_id":null,"musicians":[{"id":"ana","name":"Ana","role":"leader","joined":false}]}
{"v":1,"type":"join","id":2,"musician_id":"ana"}
{"v":1,"type":"ok","re":2}
{"v":1,"type":"audio.ticket","id":3}
{"v":1,"type":"ok","re":3,"ticket":"t-9b1e0c"}
{"v":1,"type":"set_send","id":4,"source":"in:12","db":-4.0}
{"v":1,"type":"set_master","id":5,"db":0}
{"v":1,"type":"ok","re":5,"applied_db":0}
{"v":1,"type":"pin","id":6,"role":"leader","pin":"482913"}
{"v":1,"type":"ok","re":6,"token":"k-3f0d7a51c2e94b6a8d11f0e2a7c5b390"}
{"v":1,"type":"transport.jump","id":7,"section_id":"chorus-2","at":"bar"}
{"v":1,"type":"transport","state":"playing","song_id":"gentle-hill","setlist_id":"2026-11-29","index":0,"position":3500000,"section_id":"verse-2","bar":22,"beat":3,"pending":{"type":"jump","section_id":"chorus-2","at_sample":3568000},"queue":[{"type":"jump","id":7,"by":"Ana (leader)","bars_left":1,"section_id":"chorus-2","at_sample":3568000}],"repeat":null,"by":"Ana (leader)"}
{"v":1,"type":"transport.play","id":8}
{"v":1,"type":"error","re":8,"code":"stage_locked","message":"The engineer has locked stage control."}
{"v":1,"type":"routing.set","id":9,"patch":{"...":"ROUTING.md"}}
{"v":1,"type":"error","re":9,"code":"needs_confirm","message":"click goes to house output 9","token":"c-7f3a","outputs":[9]}
{"v":1,"type":"ping","t_client":1764160000123}
{"v":1,"type":"pong","t_client":1764160000123,"t_server_us":815533201}
```

## 10. Player API and Mix API (TypeScript, for the phone and desk UIs; the design track builds on these)

```ts
type PlayerState = "idle" | "connecting" | "playing" | "reconnecting" | "server_lost";
interface PlayerStats { buffer_ms: number; target_ms: number; underruns: number; late: number; lost: number;
  played: number; rtt_ms: number; latency_ms: number | null; output_latency_ms: number | null }
interface Player {
  connect(baseUrl: string, musicianId: string): Promise<void>;   // /ws hello + join + audio.ticket, then /audio
  start(): Promise<void>;                                       // must run inside a user tap (browser rule)
  stop(): void;
  setBuffer(mode: "safer" | "balanced" | "faster"): void;
  onState(cb: (s: PlayerState) => void): () => void;            // returns an unsubscribe
  onStats(cb: (s: PlayerStats) => void): () => void;            // once a second
}
interface MixApi {
  getMix(): Mix;                                                // Mix as in section 5.4
  setSend(source: string, db: number | null): Promise<number | null>;   // resolves to the applied value
  setMute(source: string, on: boolean): Promise<void>;
  setMe(sources: string[]): Promise<void>;
  setPan(source: string, pos: number): Promise<void>;
  setMaster(db: number | null): Promise<number | null>;
  moreMe(step: 1 | -1): Promise<void>;
  setTone(t: "warmer" | "natural" | "brighter"): Promise<void>;
  onMix(cb: (m: Mix) => void): () => void;
}
```

## 11. Change log (orchestrator, between build waves)

- 2026-11-26 after wave A: `meters` push added: engineer at 15 Hz `{inputs: {<n>: peak_db}, groups: {<id>: peak_db},
  mixes: {<musician_id>: [l_db, r_db]}, limiter_gr: {<musician_id>: db}}`; a phone at 10 Hz
  `{sources: {<source>: peak_db}, mix: [l_db, r_db]}` for its own mix only.
- 2026-11-26 after wave A: engineer message `strip.set_fx_send {input, fx: "reverb" | "delay", db}` (null..+6), the
  shared send of an input into an effect (section 7).
- 2026-11-26 after wave A: the engineer `stats` push is `{phones: [ {musician_id, buffer_ms, underruns, lost, rtt_ms,
  output_latency_ms, last_seen} ]}`.
- 2026-11-26 after wave A: `pending.type` is one of `jump`, `loop`, `stop`, `next_item`, `vamp_exit`.
- 2026-11-26 after wave A: replies carry `applied_db` for dB setters and `applied_pos` for `set_pan`.

- 2026-11-26 during wave B: musician message `reset_mix {}` restores that musician's default mix ("Engineer's mix");
  engineer message `mix.set_default {musician_id}` saves the current mix as that default; a new musician's default is
  the mix it was created with. Both are saved state.

- 2026-11-26 during wave B: the engineer `state` also carries `catalog: {songs: [{id, title, artist, key, bpm,
  length_samples, sections: [{id, kind, label}]}], setlists: [{id, name}]}`, `devices: [{driver, name, inputs, outputs,
  rates}]`, `midi_ports: {in: [names], out: [names]}` and `join: {url, wifi_name}`.
- 2026-11-26 during wave B: engineer `mix.set_tone {musician_id, tone}` (as 5.1 `set_tone`).

- 2026-11-26 during wave B: a phone's `state` adds `sources: [{source, name, role, color}]` (every source in its mix,
  with the engineer's names); a leader's `state` also adds `catalog` (as the engineer's) and `group_levels`.
  The engineer `state` adds `library_groups: [{id, name}]`. Engineer messages `song.get {song_id}` -> `ok {song}` and
  `setlist.get {setlist_id}` -> `ok {setlist}`.

- 2026-11-26 wave C: engineer message `settings.set {wifi_name}` (saved state; shown in `join.wifi_name` and on the
  desk's join card).

- 2026-11-26 wave C: with no running audio device, `transport.play` answers `device_error` (reason `open_failed` or the
  device's own); the engineer `state` carries `fx_sends: {<in>: {reverb: db, delay: db}}`.

- 2026-11-26 after review: a `monitor` output for a musician with no phone gets safe start and the fade-in when it is
  first patched; the engineer state carries `fx_sends` (done).

- 2026-11-26 owner, "no certificates for phones": a PLAIN HTTP door on port 8842 (`--http-port`) serves the same pages
  and sockets (`/`, `/desk`, `/ws`, `/audio`) next to HTTPS on 8843. A BAND PASSWORD gates phones: `join` without a
  valid musician token needs `password` when one is set; a wrong one returns `password_wrong` and counts toward the
  same per-address lockout as PINs (`pin_locked`). On first run the server sets a simple generated password (a word
  and two digits); the engineer changes it with `settings.set {band_password}`; it is saved in state.json in clear (it
  is read out to the band) and the engineer state shows it with `join {url, http_url, wifi_name, band_password}`.
  Over plain HTTP the phone player falls back to ScriptProcessorNode (AudioWorklet needs a secure page) and keeps the
  screen awake with a silent looping video (the Wake Lock API needs a secure page). Tokens and passwords are not
  encrypted on the plain door: band WiFi only.

- 2026-11-26 E2E fix wave (owner chose option C):
  - source `house`: the stereo sum of every stem group after its house level (never click or guide), for small
    devices; usable on house outputs and in mixes.
  - The default patch fits the device: 10 or more outputs -> groups on outputs 1-8 and `listen` on the last pair;
    2-9 outputs -> output 1 stereo = `house` (and `listen` on 3-4 when there are 4 or more). A device change refits
    the default patch; an output beyond the device is `out_of_range` (a saved patch that no longer fits is refitted
    with a danger alert).
  - New mixes: master 0 dB, sends -6 dB for every input, stem group, click and guide (effect returns off). The phone
    bus limiter still holds the ceiling.
  - The selected setlist and index are saved state; `setlist.save` selects the saved setlist when none is selected.
  - `solo.set` may name `mix:<musician_id>` (cue that musician's whole mix).
  - The engineer state carries default input strips from the start (each module's defaults).
  - `join` gains `candidates: [host]` (the PC's LAN addresses, best first: the adapter with the default route; VPN,
    Tailscale, Hyper-V, WSL and VirtualBox adapters last) and the engineer picks with `settings.set {join_host}`.
  - `--device null` runs a real-time silent device with no hardware (for tests and demos).

- 2026-11-26 UI fix wave (user stories, docs/research/16):
  - `song.import` can take minutes (every stem is converted). It runs beside its socket: the socket keeps answering
    `ping` (so it is not dropped after 6 s) and other commands, and the reply (`ok {song, warnings}` or the error)
    comes on the same socket when the import ends. Clients wait for it for up to 10 minutes.
  - The default input strips in the engineer state carry the activity the engine really runs: `trim`, `cut` and `eq`
    active (at neutral defaults), `gate` and `comp` bypassed. A new input passes unchanged until the engineer
    switches a module on.
  - `ping.t_client` may be any JSON number: browsers' clocks carry a fraction of a millisecond. The server echoes it
    unchanged in `pong`. (Before this, every browser ping was refused as `bad_message`, so the server dropped every
    browser socket after 6 s and the page reconnected in a loop.) Clients send whole milliseconds.
  - Engineer message `setlist.get {setlist_id}` (already in the wave B line) is what the desk uses to open any saved
    setlist for editing, loaded or not.

- 2026-11-27 desk polish wave (library and import; engineer only):
  - Import roots: `song.import` and `library.browse` only touch paths inside the import roots, which are the
    engineer setting `settings.set {import_roots: [absolute folder paths]}` (saved state; default: the user's Music
    folder) PLUS the library folder, which is always a root. A root that does not exist is `not_found`, a relative
    one `bad_message`. Paths are compared after resolving `..` and links (canonical form); anything outside every
    root is `not_allowed`, checked before the path is read. The engineer `state` carries `import_roots` (the
    effective list: the setting, then the library folder).
  - `library.browse {path?}` -> `ok {path, parent, entries}`. Without `path` (or null): `path: null,
    parent: null` and one entry per root. With a path: `parent` is the folder above it, or null when the path is a
    root (back to the root list). `entries`: `[{name, path, kind: "folder" | "zip", stems}]`, folders and .zip
    files only, sorted by name ignoring case; `stems` = the WAV / AIFF files directly in that folder (0 for a
    ZIP: it is not opened). Hidden entries (a leading dot) and the library's own `songs`, `setlists` and
    `drafts` folders are left out. Errors: `not_allowed` (outside the roots), `not_found` (not a folder).
  - Re-import: `song.import` of a path that a saved song was imported from (the same `source.from`, compared in
    canonical form) gives a draft with THAT song's id, and the reply adds `updates: true`. The draft keeps the
    saved song's title, artist, key, tempo map, first downbeat, MIDI program, the sections that still fit the new
    length, and for each stem with the same name its role, group, level, pan and house flag; the audio is converted
    again. `song.save` of such a draft replaces the song's stems (files the new song no longer names are removed)
    and answers `busy` while that song is loaded in the transport and not stopped. Any other import still gets a
    new unique id.
  - Push `import` to every engineer socket while a `song.import` runs: `{path, state: "running" | "done" |
    "failed", stem, index, total, percent}`: `stem` is the name of the stem being converted (null before the first
    and after the last), `index` its 1-based number, `total` the number of stems, `percent` 0..100 of the whole
    import (whole number, never falls). One push when the stems are counted (percent 0), one or more per stem, and a
    last one with `done` (percent 100) or `failed` just before the reply.
  - `song.delete {song_id}` -> `ok {setlists: [names]}`: removes the song folder (or an unsaved draft and its
    staged stems) and takes the song out of every saved setlist that is not loaded; `setlists` names the ones it
    changed. Refused with `busy` and a message that says why: the song is loaded in the transport and not stopped
    ("... is playing: stop it first"), or it is in the loaded setlist ("... is in the loaded setlist ...: take it
    out or load another setlist first"). `not_found` for an unknown id. The desk asks before it sends this.
  - As built: a relative path in `song.import` or `library.browse` is `bad_message`; `library.browse` leaves out a
    root that no longer exists and a folder the system will not open; the stems count for 0..90 percent, the padding
    step is 99; `song.source.from` is the plain path (no `\\?\` prefix); the `busy` answer of `song.save` applies
    only to a draft that replaces a saved song.

- 2026-11-27 phone polish (Fable B): `set_buffer` modes are STARTING targets; the phone's jitter buffer adapts from
  there to measured jitter. The phone's `latency_ms` (stats and health chip) includes the browser pipeline (jitter
  buffer, ScriptProcessor block, baseLatency, outputLatency). Basic audio (plain HTTP) starts at Balanced.

- 2026-11-27 fix wave (docs/HANDOFF.md section 3):
  - `pin` for a role that has no PIN set answers `pin_not_set` (new code; before: `not_allowed`). A leader PIN given
    by a musician who is not marked leader stays `not_allowed`.
  - `settings.set {import_roots}` saves each root in canonical plain form (links and `..` resolved, the system's
    separators, no `\\?\` prefix), so the roots list in `state.import_roots` and the paths of `library.browse` read
    the same way.
  - The `import` push also moves while a stem is converted (`percent` rises within the stem, at most about 4 pushes a
    second per import); `stem`, `index`, `total` and "never falls" as before.
  - Safe start is per listener path (section 8): a phone that joins or reconnects ramps ITS OWN phone stream only; a
    `monitor` output already playing that mix keeps its level. Unfade, a device restart and a monitor's first patch
    still ramp every path they touch; the ceiling and "Fade all ears" are unchanged.
  - Device choice: the saved device and the device the engine retries are always the same one. A newly chosen device
    that does not open while another device runs is dropped: the engine goes back to the device in force (through
    safe start), the saved state keeps it, and the answer is `device_error` (`open_failed`) with an alert. When no
    device was running, the new device is saved and retried every 2 s, as at start.

- 2026-11-27 owner decisions after the fix wave:
  - `transport.loop {section_id, on: true}` for a section the playhead has already passed (its end at or before the
    playhead) jumps back to that section's start at the next bar (the splice of `transport.jump` with `at: bar`) and
    repeats it until off: `state` is `looping` from the call, `pending` shows `jump` to that section until the
    splice, then `loop`; `on: false` before the splice cancels that jump. The current section and a section ahead:
    unchanged (it loops when the playhead gets there). The jump-back is the one pending action like any other (the
    latest command wins): it replaces a pending jump or stop, and a later `transport.loop` (another passed section:
    a new jump-back; the current section or one ahead: no jump) or `transport.vamp {on: true}` before the splice
    replaces it, so the loop or vamp asked for last is the one that runs.
  - Section 8: EVERY time a `monitor` output is patched (its first patch, and again after it was removed or pointed
    at another musician's mix) it goes through safe start and fade-in. A phone joining still does not touch a monitor
    already playing. A `safety.set` during that fade-in reaches it like any running fade-in (section 8).
  - `library.browse` entries add `song_id`: the id of the saved song that was imported from that folder or ZIP (the
    same `source.from`, compared in canonical form as for re-import), else null. The desk uses it to show what is
    already in the library, to skip it in "Import all", and to offer the rest in the setlist editor (imported and
    saved when picked; a song that needs review is not saved and the desk says so).

- 2026-11-27 live import of 31 multitrack folders and ZIPs:
  - `song.save` runs beside its socket like `song.import` (a big song's stems are moved into the library and the
    catalog is read again): the socket keeps answering `ping` and other commands; clients wait for the reply for up
    to 10 minutes.
  - A WAV or AIFF stem whose audio ends before its header says (a cut-off file) is imported with what is there; the
    rest is silence (the usual padding to the song length) and `warnings` names the stem and how much was missing.
  - Desk (no protocol change): "Import all" and the setlist picker skip a ZIP that sits in a song folder next to a
    folder of stems (the ZIP is the download, the folder its unpacked copy); a lost connection stops "Import all"
    and says which songs were not tried.

- 2026-11-27 owner, stem names: import gives a name no rule recognises the general role `other` (group `other`,
  `house: false`, named in the import warnings) instead of `role: null`, so such songs save without a review;
  trig / trigger -> drums and singer -> vocals join the name rules (SONG-PACKAGE section 1).

- 2026-11-27 owner, phones with the screen off, HTTPS, mixer and a waveform transport:
  - Phone player (no protocol change): sets `navigator.audioSession.type = "playback"` where the browser has it, and
    resumes its AudioContext when the system suspends or interrupts it while the player should run.
  - TLS: `--tls-cert <pem> --tls-key <pem>` makes the HTTPS listener use that certificate chain (for example a leaf
    signed by this PC's mkcert root CA, which the owner's phones already trust) instead of the server's own CA; `/ca.crt`
    then answers 404 (the server has no CA of its own to hand out).
  - `transport.seek {position}` (leader and engineer; the stage lock applies; playing only, else `not_playing`): the
    playhead moves to `position` samples (clamped to the song) at once with the jump splice (5 ms equal-power). It
    cancels a pending jump, stop or loop-back; a loop or vamp ends unless `position` is inside the repeated section.
  - `song.waveform {song_id}` (leader and engineer; a read, so the stage lock does not apply) -> `ok {waveform: {length_samples, bins, peaks}}`: `peaks` holds
    `bins` (1000) whole numbers 0..255, the loudest sample of any stem except click and guide in each equal slice of
    the song. Worked out on the first request and kept as `waveform.json` in the song folder; a `song.save` that brings
    new audio removes it (`not_found` for an unknown song).
  - Desk (no protocol change): the Mix page shows muted or inactive strips with colours, never faded; the Playback page's
    house card gets "Ears only" per stem group (house level off, the level comes back when switched on) and click and
    guide on, off and level for every musician at once (each musician's own send; never to the house).

- 2026-11-27 owner, the strip on every phone: `song.waveform` may be read by any joined phone (musician or leader) and
  by the engineer (still a read: the stage lock does not apply; a socket that has not joined is `not_allowed`). The
  pages `/` and `/desk` are sent with `Cache-Control: no-cache` so a browser always checks for a new build (the
  hashed files under `/assets/` may be kept).

- 2026-11-27 Sunday walk, wave 1 (docs/research/17 sections E-F, owner chose wave 1):
  - A musician's `state` also carries `catalog` (the same as the engineer's and a leader's), so every joined phone can
    name the song that plays and its sections. Before, only the engineer and a leader had it, and every musician phone
    showed "No song loaded" while a song played.
  - New 5.1 message `leave {}` (a joined musician or leader socket) -> `ok {}`: the seat is freed at once (every
    client sees `joined: false` for that musician, as after a socket drop), the phone's mix stream ends, and the socket
    stays open but not joined (role null, as after `welcome`). The musician's token stays valid, so picking the name
    again joins without the band password. A socket that has not joined gets `not_allowed`. The phone's "Stop
    listening" sends it; before, it only stopped the player and the desk kept the musician as listening.

- 2026-11-27 Sunday wave 2, listen at the PC (owner approved the spec):
  - `solo.set {source: "house", musician_id: null, on}`: the engineer's listen bus plays the stereo house sum (ROUTING
    section 2: every stem group after its house level, never click or guide; the house delay does not apply to
    listening). Like every solo it never changes a phone or a house output. `house` with a `musician_id` is
    `bad_message`.
  - `patch.device.exclusive: true | false | null` (ROUTING section 1; absent = null = the driver's own setting). Only the
    ASIO driver named "FlexASIO" takes true or false; a non-null value on any other device is `bad_message` (cpal
    0.18.2 opens a WASAPI endpoint in shared mode only; another ASIO driver decides for itself). A `device.select` that
    changes `exclusive` writes FlexASIO's settings file (%USERPROFILE%\FlexASIO.toml): `backend = "Windows WASAPI"`
    and `wasapiExclusiveMode` in `[input]` and `[output]`, every other line kept (a missing file is created with
    just those lines), then closes and reopens the device through safe start (section 8: every listener path ramps
    from the safe level). A file that cannot be written gives `device_error` (reason `open_failed`, the message says
    why): the device keeps running and the saved patch keeps the old value. At start the engine writes the saved
    non-null value before it opens FlexASIO. The engineer state's `devices` entries add `exclusive: "settable" |
    "shared_only" | "driver"` (FlexASIO / a WASAPI endpoint / any other ASIO driver).
  - Desk (no protocol change): choosing "Your headphones (Listen)" for an output moves the listen output there as a
    stereo pair with the next output when that output is free; otherwise the Routing page says in words why not.

- 2026-11-27 Sunday wave 2, fade out the tracks (owner: a fixed 3 s fade):
  - `transport.stop {when: "fade"}` (leader and engineer; the stage lock applies; playing only, else `not_playing`):
    every stem of the song (click and guide included) ramps from its level to silence over 3 s (a raised-cosine gain
    curve) starting when the command is accepted; then the transport stops as after `stop now`. Live channels and
    the effects are not touched, so the band carries on in every ear and in the house. While it fades, `state` keeps
    its mode and `pending` is `{type: "fade_out", by}`; a `transport.stop {when: "now"}` ends the fade at once (the
    usual 50 ms ramp from the level the fade reached); every other transport command (play, jump, loop, vamp, seek,
    cue, setlist.select/next/prev) answers `busy` until the fade is over. The phone and the desk say "Fading out the
    tracks" for this pending action.

- 2026-11-27 Sunday wave 3 (owner approved the recommendations of docs/research/17 section F, items 11-13):
  - Messages to phones. `message.send {to: musician_id | null, text}` (engineer and leader; a message is not a
    transport command, so the stage lock does not apply) -> `ok {message_id, to: [musician_ids it went to]}`. `text`
    is 1 to 80 characters after trimming, else `out_of_range`; an unknown `to` is `not_found`; `to: null` is every
    joined phone except the sender's own. The server pushes `message {message_id, from, text}` to each of those phones
    (`from`: "Engineer", or the leader's name with " (leader)"). A phone shows it over the top of its screen for 5 s,
    never moving a fader, and answers `message.seen {message_id}` once it is shown; the server then pushes
    `message_seen {message_id, musician_id}` to the socket that sent the message. Messages are not saved. The desk and
    the leader's phone offer ready-made texts ("Chorus again", "Watch me", "Last time", "Check your earbuds") as well
    as typing.
  - A sound gap on a phone (section 8). A musician's `state` adds `safety: S` (its own settings). When no audio packet
    has come for 1 s while the phone listens, the phone says "Reconnecting: no sound from the server" (its delay figure
    gives no number meanwhile). When packets come again after such a gap, the phone ramps its own output from
    `safe_start_db` below its level back to its level over `fade_in_ms` and says "Sound is fading in" (the server
    cannot see a gap its socket survived). The phone ramps at every start and after every such gap, also when the packets
    carry the fade flag (changed 2026-11-30: a gap late in the server's own ramp came back near full level).
  - Tempo per section (desk only, no protocol change; SONG-PACKAGE section 3 `tempo_map`): the song editor offers "Tap
    tempo" (the average of the last taps sets the song's bpm) and a tempo per section, which is a `tempo_map` entry at
    that section's start. A tempo_map entry must be on a bar line of the segment before it (SONG-PACKAGE rule): when
    the section's start is not (a tapped tempo moves the bar grid under sections kept in samples), the entry goes on
    the section's first bar line after its start and the editor says at which bar; a section with no bar line inside
    it is refused with a sentence naming it. The desk's bar maths (bar numbers, sections from text, Mark a section here,
    the waveform strip's bar grid) follow the whole tempo map, not only its first entry.

- 2026-11-27 Sunday wave 3, the delay a musician hears: the phone's `stats` (5.1) adds `latency_ms` (number or null: the
  phone's own ear delay, the figure its health chip shows: the age of the audio it plays plus the browser's pipeline and
  output; null while it has no figure), and the engineer's `stats` push carries it in each phone's entry. The desk's
  Musicians card names the delay from it ("Measuring" while null); "Round trip" stays the network figure.

- 2026-11-28 audio over WebRTC, beside `/audio` (owner: both paths, a phone chooses; a test today, polish later):
  - New 5.1 message `rtc.offer {sdp}` (a joined musician or leader socket, else `not_allowed`; an SDP that cannot be
    read is `bad_message`) -> `ok {sdp}`: the server's answer (ICE lite, no trickle), with host candidates for the
    PC's LAN addresses and 127.0.0.1 on one UDP port the engine owns: `--rtc-port <port>` (default 8844; 0 = any free
    port, for tests). The phone opens ONE data channel labelled "audio", unordered with no retransmits; the server
    sends that musician's mix on it as the same packets as `/audio` (section 6), one packet per message, through the
    same safe start, ceilings and "Fade all ears". The peer connection closes when the phone leaves, is released,
    taken over or its `/ws` socket drops, as `/audio` does. One path per musician at a time: opening one (a new
    `/audio` socket or a new peer connection) ends the other.
  - The phone's `stats` add `transport: "websocket" | "webrtc"` (the path its audio arrives on), and the engineer's
    `stats` push carries it per phone.

- 2026-11-28 smoothing on the phone (no protocol change; both audio paths): the jitter buffer conceals a gap of 1 to 4
  lost packets by repeating the last packet with a gain that falls to silence across the missing frames (the timeline
  is kept, so the delay does not change) and fades the next packet in over 2 ms; a longer gap, an underrun (the buffer
  runs dry) and a trim of a burst fade out and back in over 2 ms instead of a hard cut. Concealment is never louder
  than the last packet, and the phone's own safe start (section 8) still applies on top.

- 2026-11-30 player phase 0 (docs/PLAN-PLAYER.md; owner: "get to the end", the recommended defaults of its section 3):
  - A jump, a seek, a repeat pass and a song start no longer set the discontinuity flag (section 6): the stream to a phone
    is continuous, and dropping its buffer silenced the whole mix for 19 to 77 ms. The flag stays for a device restart and
    a resync.
  - Ears before the house level (section 4). A group's house level and house mute never change a musician's mix, a
    `monitor` output, a solo or a phone's meters. The `house` source stays the sum after level and mute, so a mix that
    contains `house` follows it. The house delay and the engineer's `groups` meters are after level and mute; the
    engineer's `meters` push adds `group_sources` (`{<group>: db}`, before level and mute; phones' meters use these).
    A stem with `house: false` plays in its group in the ears and never on a house output or in `house`.
  - `tracks.set_group_mute {group, on}` (5.2: leader and engineer, the stage lock applies; an unknown group is refused as
    `tracks.set_group_level` refuses it): silent in the house, the level kept. `state` (engineer and leader) adds
    `group_mutes` (`{<group>: bool}`, every library group) and `delta` carries its changes; saved and restored. A MIDI
    map may use it. The desk's "Ears only" is this mute. The group level `null` (off in the house) stays.
  - Setlist items have an `id` (SONG-PACKAGE 5). `setlist.save` answers `ok {setlist}` (the list as saved, with every id).
    `setlist.select` takes `item_id` instead of `index` (exactly one of the two, else `bad_message`; unknown: `not_found`).
    The `transport` push adds `item_id` (of the playing or ready item, null for a cued song) beside `index`, and the pending
    `next_item` adds `item_id`. When a save changes the loaded setlist, the playing, ready and next items are found again
    by id: rows may move, be added or be deleted while a song plays. When the playing item was deleted, its song plays to
    its end, then the first later item of the old list that still exists is next and is NOT started by itself.
  - An unreadable song or setlist file never hides the rest of the library: it is skipped and an `alert` (warn) names it. A
    save that would overwrite an unreadable file first keeps it as `<name>.bad`.
  - Stem reading: the next setlist item (and its start) is loaded from the moment it becomes next. A full page pool never
    starves what is playing.

- 2026-11-30 player phase 2, the queue and live control (docs/PLAN-PLAYER.md):
  - Queue. `transport` (the push and `state.transport`) replaces the single `pending` by `queue`: a list in the order the
    entries will happen, each `{id, type, by, bars_left, ...}`: `jump {section_id, at_sample}`, `stop {at_sample}`,
    `next_item {index, item_id, song_id}`, `fade_out {}`. At most one jump or stop (the last press wins and replaces the
    other), one next_item, one fade_out. `id` is a number that only grows; `by` is who pressed it (each entry keeps its
    own); `bars_left` is the number of bar lines still to pass, the one it lands on included (1 = at the next bar line, 0 = inside this bar), null when it is not known (`next_item`
    without sections, outside the bar grid). `repeat` beside it: null, or `{section_id, mode: "once" | "keep", passes}`
    (`passes` = how many times the section has been played since the repeat began, 1 in the first pass). `pending` stays in
    the push for one release, filled as before, so an open page keeps working.
  - `transport.cancel {queue_id}` (leader and engineer, stage lock): drops that jump, stop or next_item. A fade_out cannot
    be cancelled (`busy`); an entry that already happened or is unknown is `not_found` (a late press never starts anything).
  - `transport.jump.at` adds `section_end`: the end of the section that plays (in no section: the next section start, else
    the song's end). While a repeat runs on that section the jump happens at its end and ends the repeat.
  - `transport.repeat {mode: "off" | "once" | "keep", section_id?}` (leader and engineer, stage lock; playing only): `keep`
    repeats the section (default: the one that plays) until off; `once` plays it one more time and then goes on; `off`
    lets it end and goes on, whatever started it (a loop, a vamp or a repeat). `transport.loop` and `transport.vamp` stay as
    they are (MIDI maps) and show up in `repeat` as `keep`.
  - Fade length: `transport.stop {when: "fade", fade_ms?}` (500..15000, else `out_of_range`; default: the show setting).
    `settings.set {player: {fade_ms}}` (engineer; saved; default 3000); `state` (engineer, leader) adds `player: {fade_ms}`.
  - `transport.unfade` (leader and engineer, stage lock): while the tracks fade out, brings them back: from the gain the fade
    reached to full in 500 ms (a raised cosine, never louder than before the fade); afterwards the song plays on. Not
    fading: `not_playing`. The entry fade_out carries `ends_at_ms` left (`ms_left`).
  - MIDI learn: `midi.learn {on}` (engineer). While on, MIDI input runs NO action; each message (the last one) is pushed to
    the engineers as `midi.input {input}` where `input {type, channel, number, value}` is the message (the frame's own
    `type` key is the message name, so the kind sits in `input.type`: note_on | cc | pc; number null for pc, value =
    velocity, CC value or program). It ends by itself 30 s after it was switched on, when the
    engineer socket that switched it on closes, and when the stage lock is switched on; `state` (engineer) adds
    `midi.learning: bool`.

- 2026-11-30 player phase 3, transitions (docs/PLAN-PLAYER.md):
  - Setlist items (SONG-PACKAGE 5) add `transition: "crossfade" | "overlap" | "click_on"` beside `stop` and `auto_next`,
    `transition_ms` (500..15000, default 5000; crossfade and overlap only) and `end_section` (null, or a section id of the
    song: the item ends at that section's END instead of the song's). A list that uses a new value is written with
    `schema: 2`; the first time a schema 1 file becomes 2 the old file is kept as `<id>.v1`.
  - Crossfade and overlap. The transition starts `transition_ms` before the item's end, moved EARLIER to the bar line of the
    outgoing song at or before that point (no bar grid: at that point), never before the item's first bar. From there the
    next item plays from its start (or start_section) WITHOUT a count-in. Crossfade: every stem group of the outgoing song
    falls and of the incoming one rises over the transition (equal power). Overlap: both at full level, the outgoing one
    plays to the item's end. The last item, an item whose next item is missing or not playable: as `stop`.
  - One click. Click and guide of the outgoing song ramp to silence over 50 ms when the transition starts; click and guide of
    the incoming song play at full level from its start (they are not part of the fade). There are never two clicks.
  - `transport.go_next {fade_ms?}` (leader and engineer, stage lock; playing only): a crossfade to the next item now, at the
    next bar line of the playing song, over `fade_ms` (500..15000, default the show setting `player.fade_ms`). While a
    transition runs, and in a block where a transition is due (that one starts on the same bar line and the press would go
    with it): `busy`. No next item: `not_found`. The queue shows it as `go_next {item_id, song_id}` until it starts, and it
    can be cancelled.
  - While a transition runs the incoming song is the playing one: `song_id`, `position`, `item_id`, the queue, jump, repeat, seek
    and stop bar / section_end are about it. `transport` adds `transition`: null or `{kind, from_song_id, ms_left}`. `stop now`
    ends both songs in 50 ms; `fade` fades both; `unfade` brings both back to where their gains would be. One
    `Stopped`, one MIDI song start (the incoming song's). A jump, repeat or seek moves the incoming song only; the outgoing
    one goes on fading. No discontinuity flag.
  - The outgoing song finishes its own shape, also when the incoming item ends under it (a `transition_ms` longer than that
    item, or an item shorter than the outgoing one's under an overlap): a crossfade keeps falling to its own end, an overlap
    plays to the outgoing item's end and then ramps out over 5 ms. Only a stop (in any form, a `fade` included) and a
    `click_on` item ending cut it short. A third item that starts while an outgoing song is left (a `crossfade` /
    `overlap` row that could not start; an `auto_next` row) starts without a transition of its own: a new transition
    starts only when no outgoing song is left.
  - A stop is a person's decision: a `stop` whose `bar` / `section_end` line falls before the item's end (inside the
    transition or before it) wins, and no transition starts. Nothing accepted is dropped in silence: an act that can no
    longer happen leaves the queue with the `transport` push (a jump queued on the outgoing song goes when the transition
    starts, it was about that song).
  - Never a silent start: the next item is loaded from the moment it becomes next (an item with an arrangement from its
    first block's first sample, an early offset included). If its first second is not loaded when the
    transition would start, an auto transition is held: the outgoing song plays to its end, then the item starts as
    `auto_next`, and an `alert` (warn) says so. A `go_next` press goes through the same decision (the audio thread asks its
    page pool in the block the bar line falls in): not loaded, it does NOT start; the entry stays in the queue and is tried
    again at the next bar line, with one `alert` (warn) per press, and past the item's end the item plays to its end and
    starts the next one as `auto_next`. (The audio thread decides this from the page pool; the control thread learns it as a
    report, as it learns commands.)
  - `click_on`: when the item ends, the tracks end and a click goes on (the count-in click, ears only, routed like `click`) at
    the song's last tempo and time signature, on its bar grid, until stop, play, next + play or go_next. The transport state is
    `click`; `transport.click {on, bpm?, beats?}` (leader and engineer, stage lock) starts (stopped only, else `busy`; bpm
    20..300, beats 2..12 default 4), changes (state `click`) or stops it. Stop in any form ends it. Play starts the ready item
    and ends the click on the new song's count-in. A click never reaches the house (ROUTING 2).
  - The click on its own, in full (owner, 2026-11-30):
    - The first click after a `click_on` item is the next beat line of the old grid (`end_section`'s end when it names
      the item's end), the click itself when the song ended exactly on one, and the bar and beat counts go on from that
      line's. `transport.click {on: true}` while stopped starts at once: its first click is accented, bar 1 beat 1, at
      `bpm` (default 120) and `beats` (default 4).
    - A change (`on: true` while the click runs) takes effect at the next beat: the beat that comes next keeps its place
      and the grid runs on at the new tempo and bar length from it. `on: false` with no click running is `not_playing`.
      While a song plays (count-in included) `on: true` is `busy`.
    - The push: `state: "click"`, `click: {bpm, beats}`, `bar` and `beat` of the click grid; the ready item (the one
      play starts) in `song_id`, `item_id`, `index`, `setlist_id` and `position`, so a page shows it while it runs.
    - `stop {when: "now"}` and `stop {when: "fade"}` end it at once (nothing has a level to ramp or fade); `bar` and
      `section_end` on the click's next bar line, shown in the queue as `stop` with `bars_left`. `jump`, `loop`, `vamp`,
      `repeat`, `seek` and `transport.unfade` are `not_playing`; `setlist.select`, `next` and `prev` choose the ready
      item and start nothing.
    - `play` and `go_next` queue their start for the click's next bar line: the song's count-in clicks replace the click
      grid from that line (and never overlap it), and a song without a count-in starts on it (`go_next` takes no fade
      length there: nothing plays to crossfade). The queue shows the waiting start as `next_item` with `bars_left`;
      `transport.cancel` drops it and the click plays on; a second `play` or `go_next` while one waits is `busy`.
    - A catalog save while the click runs keeps its grid and finds the ready item and the waiting start again by id.
  - A phone and the desk show a running transition ("Crossfading to Oceans") and offer "Go to <next> now".
  - The desk's copy of the transport (its mirror, which feeds `state.transport`) never drifts: the audio thread counts a
    report its ring could not take, sends the machine's whole state for that block, and the control thread rebuilds the
    mirror from it and pushes the transport. A command whose answer was lost is answered with `device_error` (reason
    `lost`: it may or may not have run) and the push that follows carries what happened.

- 2026-11-30 player phase 4, stems and pad (docs/PLAN-PLAYER.md):
  - Live stems. `tracks.set_stem {song_id, stem_id, db?, mute?}` (engineer; at least one of the two; db null..+10; unknown:
    `not_found`): the level and mute of one stem, before its group, so it changes the ears and the house alike (ceilings and
    limiters as always). Down and mute ramp in 10 ms, up and un-mute in 250 ms. It is show state: `state` (engineer) adds
    `stem_levels: {<song_id>: {<stem_id>: {db, mute}}}` for what differs from the song, and a song's entry is dropped when the
    song stops being the playing, ready or next one. `tracks.keep_stems {song_id}` (engineer) saves them into the song
    (`default_db`, `mute`) and `tracks.reset_stems {song_id}` drops them. Neither interrupts the song that plays.
  - A stem's `mute` (SONG-PACKAGE 3, default false) starts it muted. Click and guide stems may be set like any other; they still
    never reach a house output without a confirm.
  - `solo.set {source: "stem:<stem_id>"}` (musician_id null): that stem of the playing song on the listen bus only, before its
    level. It is never in a mix or a patch.
  - The engineer's `meters` push adds `stems: {<stem_id>: db}` of the playing song, after its level.
  - A song may have up to 64 stem channels that can be set one by one; a stem past that plays at its saved level inside its group
    and answers `out_of_range` to `tracks.set_stem`.
  - A song's stems play into at most 32 buses (each named group's ears and its house, click and guide; two channels
    apiece); `song.save` refuses a song that names more (`bad_message`, the message says how many and the most).
  - Pad. Sounds are folders `<library>/pads/<pad_id>/` with a WAV per key (`C Db D Eb E F Gb G Ab A Bb B`, 48 kHz, mono or
    stereo, 6 to 120 s; missing keys are allowed). `state` (engineer, leader) adds `pads: [{id, keys}]` and `pad: {on, pad_id, key,
    db, fade_ms, now_key, problem}`. `pad.set {on?, pad_id?, key?, db?, fade_ms?}` (leader and engineer, stage lock): `key` is a
    key name or `"follow"` (the key of the playing, else the ready song; a minor key uses its root; sharps read as flats; a
    song without a key keeps the last one and `problem` says so); `db` null..0, default -12; `fade_ms` 500..15000, default
    5000. It plays in the stem group `pads` (its ears, and the house after that group's level and mute); a library without
    that group: `not_found`. On and off fade; a change of key or sound crossfades (equal power). The file loops with a 2 s
    equal-power overlap. `on` is never saved: a restart starts silent. Stop does not stop the pad; "Fade all ears" silences it
    in the ears. A missing or unreadable file: silence, and `problem` names it.

- 2026-11-30 player phase 5, arrangements and spoken cues (docs/PLAN-PLAYER.md):
  - `song.arrangements` (SONG-PACKAGE 3, default none): `[{id, name, blocks: [{id, section_id, from_bar?, to_bar?, early_beats?}]}]`.
    Ids: 1 to 32 of `[a-z0-9-]`; block ids unique in the arrangement, kept for good. `from_bar` / `to_bar` (1-based, inclusive,
    inside the section; default all of it) trim a block on bar lines. `early_beats` (0..4, default 0): the splice into this
    block happens that many beats early on both sides, so a pickup is kept (not on the first block, and only when the block
    before and the song before this block's start are long enough, else it counts as 0). `song.save` refuses an unknown section
    (`not_found`), bad bars (`out_of_range`) and an empty list of blocks.
  - A setlist item's `arrangement_id` (null = the recording as it is; list schema 2). With one, the item plays its blocks in
    order: a block that follows the one before without a gap plays on, any other is spliced (5 ms equal power) on its line; after
    the last block the item ends (`end_section` is then not allowed). The count-in is for the first block.
  - `transport` adds `block: null | {id, index, count}`, `arr_position` and `arr_length` (samples in arrangement time; null
    without one). `position` and `section_id` stay the song's. `bars_left`, section_end, repeat (the block that plays) and the
    transition start use the arrangement. `transport.jump` takes `block_id` instead of `section_id` (exactly one); a
    `section_id` means the next block of that section, else the nearest earlier one, else `not_found`. `transport.seek` takes
    `arr_position` instead of `position` (exactly one) while an arrangement plays. `start_section` must be a section of a
    block (its first one). A save while it plays applies from the next start.
  - The catalog's songs add `arrangements: [{id, name, blocks: [{id, section_id, length_samples}]}]`.
  - Spoken cues. Packs are folders `<library>/cues/<pack>/` with WAV words (48 kHz mono, at most 2 s): `intro verse pre_chorus chorus
    bridge interlude tag vamp outro custom`, `verse-2` style numbers, and `1` to `8`. `settings.set {player: {cues: {on, pack,
    db}}}` (engineer, saved; off by default; db null..0, default -6). The leader's and the engineer's `state` adds
    `cue_packs: [name]`: every `<library>/cues/<name>/` folder that holds a WAV, names sorted. When a jump, a go_next or a
    repeat that was switched on
    lands at least one whole bar later, the last bar before the landing says the section's word on beat 1 and the numbers on beats
    2 to the last; the song's guide ramps to silence (50 ms) for that bar and comes back at the landing. A repeat switched on
    says its word before its first way back only, never on the passes after it. A cancel or a newer press ends the cue in 50
    ms and brings the guide back. A section that plays in its recorded order gets no cue (the recording's guide says it). Cues are
    part of `guide`: ears only, with the guide's own house guard, and a song without a guide stem still says them. A missing word:
    no cue, one alert per word and pack; a missing pack: cues off, one alert.

- 2026-11-30 player phase 6, a copy in another key or tempo:
  - `song.render_copy {song_id, semitones, tempo_pct}` (engineer; -6..6 and 75..125, not both neutral, else `out_of_range`) -> `ok
    {song_id}` of the new song when it is done. It renders every stem offline (never on the audio thread; a low-priority thread),
    as an import job: `import` pushes report it and one job runs at a time (`busy`). Percussion, drums and click stems are
    stretched but never pitch shifted. The copy is a normal song: title + " (A, 70 bpm)" style suffix, key moved, tempo map, sections,
    first downbeat, arrangements scaled to sample positions on the new grid, levels, roles and groups kept, `source.from` naming the
    original. The original never changes. `song.render_cancel` stops the job and removes what it wrote.

- 2026-11-30 device check: before the engine opens an audio device (at start, on `device.select`, and on the 2 s
  retry) and when it lists devices, a short-lived child process of the same exe loads the driver and answers; the
  engine loads the drivers only after that answer. A child that crashes, hangs (10 s: it is killed) or answers garbage
  is a device that does not open: `device_error` with reason `open_failed` and a message in plain words, the engine
  runs on and retries every 2 s. No wire message changes.

- 2026-11-30 Windows default, rates and restart (owner, after the live crash):
  - The device `{driver: "wasapi", input_name: "Windows default", output_name: "Windows default", block}` is for practice at
    the PC. On Windows it is the first entry of `devices` when the PC has a default output: `inputs` 0, the `outputs` and
    `rates` of that output, `exclusive: "shared_only"`. When it is opened by `device.select` or at start, the engine finds
    the output that is the Windows default at that moment and opens THAT endpoint in shared mode, output only; Windows
    converts the rate, so the WASAPI rate check (ROUTING 1) does not apply to it. It never moves: a later change of the
    Windows default changes nothing. When that endpoint is lost the 2 s retry asks for the same endpoint only, and a danger
    alert names it and says to choose a device; `device.select` finds the default anew. Until an endpoint has opened once,
    each retry finds the default anew.
  - `state.device` adds `message` (string or null: why the device does not run, in plain words, with what to do) and
    `opened` (string or null: the endpoint that runs, when it is not the name in `patch.device`). Both may be absent.
  - A device that cannot run at 48 kHz says its rate and where to change it: Windows Sound settings for WASAPI, the Windows
    default output for FlexASIO (unless FlexASIO.toml names one), the mixer or its control panel for another ASIO driver.
  - `wedgeless --supervise <arguments>` runs `wedgeless <arguments>` as a child. A child that ends with a Windows crash
    code (0xC0000000 to 0xCFFFFFFF but Ctrl+C's 0xC000013A, or 0xE06D7363) is started again after 1 s, at most 5 times in 5 minutes; any other end ends the supervisor
    with the same code. After a restart nothing plays, every listener comes back through safe start (section 8), and the
    engineer's state carries a danger alert with the crash code and the time.

- 2026-11-30 audio over WebRTC, after its first independent reviews (section 8 hearing safety; the 2026-11-28 entry stays):
  - Safe start. When a phone's "audio" channel opens, the engine starts that musician's phone stream exactly as when an
    `/audio` socket opens (join or reconnect envelope, fade flag). Nothing audible is sent on a channel before that.
  - One path at a time, both ways: an opened channel closes the musician's `/audio` socket; an opened `/audio` socket closes
    the musician's peer connection. The newest path is the only one that says the phone left.
  - An `rtc.offer` is bound to the seat at the moment it is accepted: a phone that left, was released or was taken over
    after it sent its offer gets no stream. More than 3 offers in 10 s from one socket: `busy`.
  - `leave` also drops the musician's unused audio tickets, as `musician.release` does.
  - The phone ramps from the safe level (its own ramp, 2026-11-28 smoothing entry) at every start of a stream, every change of
    path, and after any gap of 1 s or more of real time, a sleep included; a buffer reset never ends a ramp early.
  - On the WebRTC path 3 s without a packet, or the connection state `failed` or `closed`, makes the phone go to `/audio`
    by itself, through the ramp, and say so; a phone that fell back stays on `/audio` until the musician chooses WebRTC again.

- 2026-11-30 transport, after the whole-range verification (rules that were unclear; the rest of the entries stay):
  - A running fade (`stop fade`) ends in a stop: no crossfade, overlap, auto_next, click_on or go_next starts while it runs,
    and a song that reaches its end inside the fade stops.
  - A repeat that keeps repeating holds the song: no transition starts until it is told to go on.
  - What a playing item is (its end, its arrangement) is taken when it starts. A save that changes them applies from the
    item's next start. An end that the playhead has already passed (a jump, a seek) no longer ends the song: it plays on to
    the song's end (or its arrangement's).
  - A stop in any form also cuts an outgoing song that still sounds when nothing else plays.
  - The outgoing song of a transition plays its own arrangement's blocks, like any playing song.
  - A transition held by a repeat or a fade that ends after its point has passed starts at the next bar line, shortened to end
    with the item; with no bar line left the next song follows the item's end, as auto_next does.
  - A re-import or a save never moves the end of what already plays (the playing and the outgoing song): targets past it are
    refused (`not_found`) until the song starts again. A queued jump whose block or section is gone is dropped.

- 2026-11-30 a start waits for its audio (owner; a 25-stem song chosen and played at once lost its first 0.6 s):
  - A start (`transport.play`, a start from the running click, `auto_next`, `transport.jump` excluded) begins at the first block
    where the audio it starts with is ready to play, so nothing of the song is lost; its count-in waits with it. It waits at most
    3 s from the moment it was due; then it starts as it did before this entry and a warn alert says the audio came late.
  - While it waits the transport says the song plays or counts in, as it will, at its start position without moving; every form of
    `transport.stop` ends the wait and starts nothing, another start replaces it, the stage lock and the queue rules are the same.
    Audio that is ready (the usual case: the ready item and the next one are loaded ahead) starts at once, as today.
  - The `transport` push and `state.transport` carry `waiting: true` while a start waits (absent or false otherwise): pages keep
    the playhead and the clock still and say "Loading". A start a save drops (its song, row or section is gone) tells the
    desk why with a warn alert and counts as a stop (`Stopped`, MIDI stop). A save that arrives as a start begins never
    changes the audio of the song that has begun, as for any playing song.
  - `transport.seek {arr_position}` lands in the block that plays that arrangement position, also when its section is played more
    than once.

- 2026-12-01 after the Fable verification (files, waveforms, the house's last line of defence):
  - `song.waveform` never holds its socket: it runs beside the socket's other messages (as an import does), one computation per
    song however many ask, and it is worked out in the background when a song is saved.
  - Import: a sample that is not a number or infinite is refused, naming the stem; a ZIP entry over 1 GiB unpacked is refused
    before it is read; two drafts never share an id. Cue words with such samples are refused as pad files are.
  - The engine never sends a device a sample that is not a number (it becomes silence) or past full scale (it is held at full
    scale), on every output; a stem file with such samples plays the same way and an alert names it once.
  - A stem's `default_db` is null..+10 and `pan` -1..1 in `song.save`, else `out_of_range`. MIDI actions obey the same ranges as
    messages. A takeover drops the old phone's unused audio ticket.
  - FlexASIO.toml: a table header with a comment after it is the same table; the file is written whole or not at all and keeps
    its line ends.

- 2026-12-01 after the second Fable verification:
  - The catalog's sections (every role) carry `start_sample` and `end_sample` beside `id, kind, label`: a phone shows section lengths
    and progress as the desk does.
  - "Fade all ears" holds through a device loss and every restart: a faded listener, monitor outputs included, comes back silent
    and stays silent until the ears are brought back (then through safe start).
  - A device input sample that is not a number becomes silence and one past 4.0 is held at 4.0, before anything reads it.
  - The server binds its ports before it opens a device or MIDI, writes a file or saves: a second start ends at once and changes
    nothing. TLS files are written whole; a leaf or key that cannot be used is made again (never an external one).
  - An `/audio` socket is not ended by its `/ws` dropping (music first): it ends with its own socket, a leave, a release, a
    takeover or the musician's next audio path. A WebRTC peer still ends with its `/ws` (2026-11-28).
  - The phone's underrun fade (2026-11-28 smoothing) also holds when a pull finds the buffer empty.

- 2026-12-01 restart after a panic (owner): a program panic in a part the sound or the whole server lives on (the main thread, the
  audio, control, stem and packet threads, the state saver, the engine's event pump, the pushes, the WebRTC driver) ends the
  process with a Windows crash code, so the supervisor starts it again as after any crash (2026-11-30: at most 5 in 5 minutes,
  safe start, a danger alert). A panic in the work of one socket, one import or job, the pad's file reader or a MIDI port stays
  where it is: the music plays on.

## 12. Fixtures

`fixtures/messages-valid.jsonl` (one message per line, each passes section 5), `fixtures/messages-invalid.jsonl`
(each line breaks one rule, named in its `_breaks` field), `fixtures/packets.json` (base64 packets: valid and
invalid, each with a note).
