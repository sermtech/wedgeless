# Building and running Wedgeless

Windows is the supported platform. The engine is Rust, the apps are TypeScript.

## What you need

- **Rust** 1.96 or newer (`rustup`), with the `x86_64-pc-windows-msvc` toolchain.
- **MSVC build tools and the Windows SDK** (Visual Studio Build Tools, "Desktop development with C++").
- **Node.js** (24 is what the project is tested with) with npm.
- For the default build with ASIO only: **LLVM** (libclang, for bindgen; set `LIBCLANG_PATH` to its `bin` folder if it is not found)
  and the **Steinberg ASIO SDK** (see below). Without ASIO you need neither.

`engine/.cargo/config.toml` uses `rust-lld` (it ships with the Rust toolchain) as the linker.

## The engine

```
cd engine
cargo build -p wl-server            # with ASIO (the default)
cargo build -p wl-server --no-default-features   # without ASIO: WASAPI and the null device only
cargo build --release -p wl-server  # an optimised build
```

The executable is `engine/target/<profile>/wedgeless.exe`. Set `CARGO_TARGET_DIR` to build somewhere else.

### ASIO

The `asio` feature compiles Steinberg's ASIO SDK (2.3.4) through the `asio-sys` crate. Either let the crate download the SDK
at build time, or unpack it yourself and set `CPAL_ASIO_DIR` to the folder that holds `common/` and `host/`. The SDK is dual
licensed by Steinberg (their ASIO license, or GPLv3); Wedgeless uses the GPLv3 option, see
[THIRD-PARTY-NOTICES.md](../THIRD-PARTY-NOTICES.md). If you give an ASIO build to other people, give them the SDK files it used
along with the source. Without the feature the engine uses WASAPI devices and the null device.

## The web apps

```
cd web
npm ci
npm run build     # type-checks, then writes web/dist
```

## Run

```
cd engine
target/debug/wedgeless --web-dist ../web/dist --device null
```

- Desk: http://localhost:8842/desk on the PC. Phones: `http://<the PC's LAN address>:8842` (plain HTTP, band WiFi only), or
  `https://<address>:8843` after the phone trusts the server's CA (`/ca.crt` on either door).
- The first run generates a band password (a word and two digits) and prints it on the console; the desk shows it too. The engineer
  can change it on the desk.
- `--device <name>` opens an ASIO or WASAPI device; `--device null` is a silent device with 32 inputs and outputs for tests and
  demos (`null:2x2` sets the counts). With no `--device` the engine waits and the desk's Inputs page chooses one.
- Ports: `--port` (HTTPS, default 8843), `--http-port` (default 8842), `--rtc-port` (UDP audio, default 8844; 0 picks a free one).
- `--data-dir` holds `state.json` (musicians, mixes, safety, the band password in clear), the generated CA and the default
  library (default `%LOCALAPPDATA%/Wedgeless`). `--library` sets the song library folder.
- `--tls-cert` and `--tls-key` use a certificate you already have; `scripts/mkcert-leaf.sh` makes one with mkcert.
- `--supervise` starts the server again after a crash.

## Tests

```
cd engine && cargo test --workspace -j 4 --no-fail-fast
cd web && npx tsc --noEmit -p . && npx vitest run
```

The end-to-end stories use Playwright against a built executable:

```
cd web
npx vite build --outDir <tmp>/dist --emptyOutDir
WL_EXE=<path to wedgeless.exe> WL_DIST=<tmp>/dist npx playwright test
```

A few timing tests can fail on a slow or busy machine; run the failing test alone. The reverb cost-ratio tests only run on
request: `cargo test -p wl-dsp --test reverb -- --ignored`.

## Optional scripts

`scripts/` holds helpers that need Python 3 (`uv run` works): `song-prep.py` suggests tempo and sections for song folders,
`make-pads.py` renders ambient pads, `make-cues.py` renders a spoken cue pack with the Windows voices, and
`mkcert-leaf.sh` makes an HTTPS certificate for the phones.
