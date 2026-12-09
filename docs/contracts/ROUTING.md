# ROUTING: the audio device, the patch and the house delay

Status: APPROVED by the owner 2026-11-26 (DRAFT 3, after two independent reviews). Related: CORE-API.md, SONG-PACKAGE.md.

## 1. Device

- ONE audio device at a time for inputs and outputs (interviews/worship-playback.md: two devices drift apart).
- `{driver: "asio" | "wasapi" | "coreaudio", input_name, output_name, block: 64 | 128 | 256, exclusive?: true | false | null}`
  (`exclusive`: FlexASIO only, CORE-API section 11, 2026-11-27 wave 2). With ASIO both names are
  the driver's name. With WASAPI and Core Audio input and output are separate endpoints and must be the same hardware,
  else `device_error` reason `mismatch`.
- This record is stored only as `patch.device`; `device.select` writes it (CORE-API 5.3).
- Drivers: ASIO first (the Steinberg SDK is fetched, docs/research/12); WASAPI is the fallback. Under WASAPI the
  "same hardware" check compares the endpoints' device container ids, and the rate check reads the endpoint's mix
  format (shared mode) or the requested format (exclusive mode).
- The engine runs at 48 kHz. A device that offers 48 kHz is set to it; one that cannot run at 48 kHz (for example an X32
  locked to 44.1 kHz) gives `device_error` reason `rate` with the device's rate in the message. The one exception is
  "Windows default" (CORE-API 11, 2026-11-30): output only, and Windows converts the rate.
- Device lost: an `alert`, phones get silence packets, the transport stops with a 50 ms ramp, the engine retries every
  2 s; when the device is back every mix goes through safe start and fade-in (CORE-API section 8).

## 2. patch.json (schema 1)

| Field | Meaning |
|---|---|
| `device` | section 1 |
| `inputs` | `[{in, name, role, color, stereo}]`: live channels; `stereo: true` pairs `in` and `in+1` |
| `outputs` | `[{out, stereo, kind, source}]`: `stereo: true` uses `out` (left) and `out+1` (right); `kind` is `house`, `monitor` (wired monitors through the desk) or `listen` (engineer, PC headphones); `source` is a CORE-API source id |
| `house_delay_ms` | section 3 (0..100, default 8) |
| `confirmed` | WRITTEN BY THE SERVER ONLY: `[{out, source, at}]`; a client that sends it gets `bad_message` |

Rules (the engine refuses a patch that breaks one, with the code shown):
- On a `house` output, the sources `click`, `guide`, `mix:*` (they contain click) and `solo` need a confirm:
  `routing.set` returns `needs_confirm {token, outputs}`; `routing.confirm {token}` (single use, 60 s, valid only for
  that exact patch) applies it and the server records `{out, source, at}` in `confirmed`. Changing that output's source
  later drops its confirm. Loading a saved patch that has confirms sends an `alert` (danger) naming them.
- An output number used twice (a stereo output uses two numbers), or outside the device: `out_of_range`.
- `listen` outputs carry only `solo`, through a limiter at -6 dBFS (the engineer's ears); one stereo output or two mono ones.
- `house` (CORE-API change log, E2E fix wave): the stereo sum of every stem group after its house level, never click
  or guide; the default for devices with 2-9 outputs.
- `monitor` outputs carry only `mix:<musician_id>` and pass that musician's phone bus (tone, master, limiter).
- A stereo source to a mono output is summed at -3 dB; a mono source to a stereo output is centred.

## 3. House delay

- Every `grp:*` source on a `house` output is delayed by `house_delay_ms`, rounded to whole samples. Phone mixes and
  `monitor` outputs are NOT delayed.
- A change while playing moves to the new delay with a 20 ms crossfade between the old and new delay taps.
- Why: the band plays to the click it hears through the phones, later than the house hears tracks from the desk; the
  delay is set from the fastest phone and the user adjusts it (interviews/worship-playback.md).

## 4. Default patch for a Behringer X32 over X-USB (32 x 32)

- Inputs 1-16 = desk channels 1-16 (on the desk the engineer sends Local 1-16 to Card Out blocks 1-2).
- Outputs 1-8 = the 8 library groups, `kind: house` (on the desk: Card In 1-8 to spare channels or aux inputs).
  Outputs 31-32 = `listen`, stereo. Nothing else is patched by default.
- Desk-side routing is the engineer's job; Wedgeless only knows device channel numbers.

## 5. Fixtures

`fixtures/patch-valid.json`, `fixtures/patch-invalid-client-confirmed.json` (the client sends `confirmed`),
`fixtures/patch-needs-confirm.json` (click on a house output; valid only after a confirm).
