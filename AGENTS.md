# AGENTS.md -- Wedgeless

All-in-one stage tool for worship and live bands: musicians' own phones as wireless in-ear monitors over WiFi (one
personal mix each) plus a multitrack backing-track player; runs standalone with any desk and audio interface. The engine
(Rust, engine/) and both web apps (React, web/) are built.

Read a child AGENTS.md when the task touches its scope.

## Project rules

- docs/contracts/ is BINDING: change the contract first, then the code; every fixture must keep passing the rules it
  states.
- Every musician, lead vocals included, monitors through Wedgeless: never propose a limit by channel type. Latency is
  the top engineering requirement, measured per phone from mixer input to ear.
- Usability and UI/UX lead.
- The engine owns ports 8843 (HTTPS), 8842 (HTTP door for phones, band password) and UDP 8844 (WebRTC audio); all three
  can be changed with --port, --http-port and --rtc-port.

## Risk code

T2: the full recipe, a test per failure mode, an independent review at the end.
- `engine/crates/wl-audio/src/**`, `web/src/core/{player,jitter,audio-output,player-worklet}.ts` -- hearing safety
  (CORE-API section 8: ceilings, safe start, fade-in, "Fade all ears", the phone's ramp after a gap): a loud ear.
- `engine/crates/wl-core/src/routing.rs` -- the house output (ROUTING section 2): click or guide in the room.
- `engine/crates/wl-core/src/transport.rs` -- the live song: a wrong stop, jump or fade cuts the band off.
- `engine/crates/wl-server/src/{auth,ws}.rs`, `engine/crates/wl-core/src/protocol.rs` -- roles, PINs, band password,
  stage lock, message checks: a phone gains powers it must not have.
- `engine/crates/wl-server/src/{flexasio,library}.rs`, `engine/crates/wl-import/**` -- writes and deletes outside
  the code (the user's FlexASIO.toml, song folders).

## Verification

Build and run instructions: docs/BUILDING.md. Rust commands run from `engine/`, web commands from `web/`.

- Loop: `cd engine && cargo test -j 4 -p <wl-core|wl-dsp|wl-audio|wl-server|wl-import>`, or `cd web && npx vitest run <files>`
- Gate: only the parts for what changed, once when the change is done.
  - Rust part (anything in engine/): `cd engine && cargo test --workspace -j 4 --no-fail-fast && cargo build -q -j 4 -p wl-server`
  - Web part (anything in web/src): `cd web && npx tsc --noEmit -p . && npx vitest run`
  - E2E part (after either; on the debug exe, `--device null`, a temporary web build): `cd web && npx vite build --outDir <tmp>/dist --emptyOutDir --logLevel error && WL_EXE=<path to wedgeless exe> WL_DIST=<tmp>/dist npx playwright test --reporter=line`
  - Contracts or docs only: `cd engine && cargo test -j 4 -p wl-core --test contract_fixtures` when a fixture or a message shape changed; else nothing.
- Full (all three parts): once at the end of a session, before a release build, and after a change to build settings.

## Child DOX Index

No child AGENTS.md yet.

