# Wedgeless

![Wedgeless](docs/images/banner.png)

**An in-ear monitor (IEM) app over WiFi, with a multitrack player built in.** Your band's phones become wireless in-ear
monitors, and your backing tracks play in the same mix.

Wedgeless runs on one Windows PC next to your audio interface. Every musician opens a web page on their own phone, picks their
name and gets a personal in-ear mix over the stage WiFi (5 GHz recommended). Nothing to install on the phones. The same engine plays
multitrack backing tracks (click and guide to the band's ears, stems to the house) from a setlist.

License: [AGPL-3.0](LICENSE). A commercial license is also available; see [License](#license).

![Professional in-ear monitors wired to a phone on a music stand through a USB-C headphone adapter: the phone shows the musician's own mix in Wedgeless](docs/images/iem-phone-pro.jpg)

**Watch the 45-second tour** (demo mode, invented data):

https://github.com/user-attachments/assets/a8ef1fd1-bdf3-41fd-98a2-410359e83d38

> **Phones: use Brave with background play turned on.** Then the sound keeps playing with the phone's screen off and the
> phone in a pocket (tested and working). In Brave's settings, look under Media for background play. In other browsers,
> keep the screen on while you play.

## Why?

I wanted an easy, fully featured in-ear monitor software solution with a few extras, such as multitrack playing, so I could
play with a band, live, and have a fuller, polished, production sound. The other options were expensive for being just
software, so I created my own.

## In-ear monitors over WiFi

The PC sends each musician's own mix to their phone over the band's WiFi, one stream per phone (WebRTC over UDP, with a
WebSocket fallback). The phone plays it in the browser into wired earbuds.

- **Use a 5 GHz network that only the stage uses**, with the PC on a cable to the router. The desk's Network check page tells
  you what to fix. What tends to help: WMM (voice priority) on, a fixed channel that is not a DFS channel, 20 MHz width, and no
  internet or video traffic on that network. Plan on about 8 phones per 5 GHz radio until you have tested more.
- **Wired earbuds.** Bluetooth adds far more delay than WiFi does.
- **Brave with background play on** keeps the sound going with the screen off. In other browsers, keep the screen on and
  the page in front while you play.
- **Latency:** the desk shows each phone's own estimate live, so you can check your setup. The whole path from the mixer to the
  ear has not been measured yet; results and the method will be published here when it has.

## Multitrack player

Wedgeless plays your multitrack backing tracks from a setlist: click and guide go only to the band's ears, the other stems
go to the house through your desk, and the leader runs the song from their phone (count-in, jump to a section, repeat, stop).

- **What to import:** a folder (or ZIP) per song with one WAV or AIFF file per instrument. Any sample rate.
- **Name the files by what they are** (`Click`, `Guide`, `Drums`, `Bass`, `Keys`, `EG`, `BGV`, `Pad`): the names set
  each stem's role. Put the tempo and key in the folder name: `Gentle Hill 72bpm Key of G`.
- **Where:** in your Music folder, or a folder you add on the desk's Library page. Then **Library** > **Choose a folder**.

![The desk's Library page: import a song from a folder of stems](docs/images/desk-library.png)

## How-to recipes

Step by step, in [docs/HOW-TO.md](docs/HOW-TO.md): [first run](docs/HOW-TO.md#1-first-run),
[set up the phones](docs/HOW-TO.md#2-set-up-the-phones), [import a multitrack song](docs/HOW-TO.md#3-import-a-multitrack-song),
[mark the sections](docs/HOW-TO.md#4-mark-the-sections), [build a setlist and play it](docs/HOW-TO.md#5-build-a-setlist-and-play-it),
[send the stems to the house](docs/HOW-TO.md#6-send-the-stems-to-the-house), [pads and spoken cues](docs/HOW-TO.md#7-pads-and-spoken-cues-experimental).

## What it does

- **Personal mixes on phones.** One mix per musician, lead vocals included, in the phone's browser. Audio goes over WebRTC (UDP)
  with a WebSocket fallback. Scan a QR code, pick your name, press Start. Wired headphones are recommended.
- **A desk page for the engineer** (`/desk`): inputs and routing, a console view with per-channel strips (trim, cut, gate, EQ,
  compressor), reverb and delay returns, musicians and the band password, a network check, safety limits.
- **Hearing safety built in.** A limiter on every phone bus with a ceiling per musician, a quiet safe start with a slow fade-in
  on every join, and a "Fade all ears" panic button.
- **A multitrack player.** Import a folder or ZIP of stems, mark sections, build setlists, play with a count-in, jump, loop and
  vamp from the leader's phone. Click and guide go to the ears only; stems go to the house outputs.
- **Standalone.** It works with any desk and audio interface (ASIO or WASAPI on Windows).

Experimental, not yet listened to much: loop pads, spoken cues, and a rendered copy of a song in another key.

## Screenshots

The screenshots use the built-in demo mode with invented data.

![The desk's Mix page: one strip per input, one mix per musician](docs/images/desk-mix.png)

![The desk's Playback page: waveform with sections, house levels and the setlist](docs/images/desk-playback.png)

| Joining on a phone | The leader's phone |
|---|---|
| <img src="docs/images/phone-join.png" width="260" alt="The phone's join screen"> | <img src="docs/images/phone-leader.png" width="260" alt="A musician's mix on the phone, with the More me button"> |

## How a Sunday goes

- **Thursday.** Duplicate last week's setlist, take out two songs, add two by typing part of their names, move the closer to the
  end. Paste a section schema ("Intro 4, Verse 1 8, Chorus 8 ...") into a new song and the sections appear on the waveform.
- **Sound check.** The PC person plays song one from the desk, picks a musician and lowers the click in their mix, raises the
  guitar for another, jumps to the chorus, stops. A musician who wants more of themselves taps "More me" on their phone.
  A guest with no app joins by QR code and gets a copy of another singer's mix.
- **The service.** The leader runs the set from a phone on the music stand: Play with a count-in, Next, loop the tag. Everyone
  else just listens and nudges their own mix. If a phone drops, it comes back through the safe start.

## Status

Early software (version 0.1.0). It is covered by automated tests (Rust engine and the web apps, including end-to-end stories
with simulated phones). It has **not** yet had much real-venue testing: an X32 desk, iOS Safari phones, ASIO drivers, a MIDI
pedal and screen readers are still to be checked. The desk shows the latency each phone estimates; no independent latency
measurement has been made, so no latency number is claimed here. Windows is the only supported platform for now. Use it
on a network you trust: the plain-HTTP door for phones is not encrypted (band WiFi only).

## Quick start

You need a Windows PC, Rust 1.96 or newer, Node.js and the build tools listed in [docs/BUILDING.md](docs/BUILDING.md).

```
cd engine
cargo build -p wl-server
cd ../web
npm ci
npm run build
cd ../engine
target/debug/wedgeless --web-dist ../web/dist --device null
```

`--device null` is a silent device for a first look. The server prints a band password on its console. Open
http://localhost:8842/desk on the PC. Phones on the same WiFi open `http://<the PC's LAN address>:8842`. Leave `--device` out and
pick your audio interface on the desk's Inputs page. Details, ports, certificates for HTTPS and the ASIO notes are in
[docs/BUILDING.md](docs/BUILDING.md).

## How it is built

- `engine/`: the Rust engine. `wl-core` (types and pure logic), `wl-dsp` (the effects), `wl-audio` (real-time audio),
  `wl-import` (song import), `wl-server` (the `wedgeless` executable: HTTPS, WebSocket, WebRTC, auth).
- `web/`: the phone app and the desk app (React, TypeScript, Vite).
- `docs/contracts/`: the binding contracts between them (protocol, routing, song package, MIDI) with fixtures.
- [AGENTS.md](AGENTS.md) has the project rules for people and coding agents who contribute.

## Contributing and security

See [CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md).

## License

Wedgeless is free software under the GNU Affero General Public License, version 3 ([LICENSE](LICENSE)). If you run a modified
version for other people over a network, you must offer them its source code; the apps link to this repository for that reason.
The copyright holder can also license Wedgeless under other terms. For a commercial license, open an issue on this repository.
Third-party code and notices: [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md). ASIO is a trademark of Steinberg Media
Technologies GmbH.
