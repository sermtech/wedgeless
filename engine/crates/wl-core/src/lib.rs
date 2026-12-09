//! Wedgeless core: the contract types (docs/contracts, BINDING) and the pure logic every other crate shares.
//!
//! No I/O here: no files, sockets, clocks, randomness or audio devices. Time comes in as arguments (engine samples at
//! 48 kHz, or milliseconds), tokens come in as strings made by the caller.
//!
//! | Module | What | Filled by |
//! |---|---|---|
//! | `types` | serde types for every contract document and message | done (wave A) |
//! | `packet` | the `/audio` packet codec and PCM helpers (CORE-API 6) | done (wave A) |
//! | `protocol` | the `/ws` envelope: decode a client frame with its error code, encode a server frame (CORE-API 3) | B1 |
//! | `library` | song.json, setlist and library.json rules (SONG-PACKAGE) | B1 |
//! | `timing` | a song's bar/beat grid and the count-in plan (SONG-PACKAGE 4) | B1 |
//! | `transport` | the transport state machine and its per-block render plan (CORE-API 5.2) | B1; run by wl-audio |
//! | `safety` | the per-musician hearing-safety gain envelope (CORE-API 8) | B1; run by wl-audio |
//! | `mixer` | personal mixes and "More me" (CORE-API 5.1, 5.3) | B1; run by wl-server |
//! | `pad` | the pad's twelve key names and a song's key text (CORE-API 11) | run by wl-audio |
//! | `cues` | the words of a spoken cue pack and the word each section speaks (CORE-API 11) | run by wl-audio |
//! | `routing` | patch rules and the click/guide confirm book (ROUTING 2) | B1; run by wl-server |
//! | `midi` | the MIDI input map and the cue output (MIDI.md) | B1; run by wl-server |

pub mod cues;
pub mod library;
pub mod midi;
pub mod mixer;
pub mod packet;
pub mod pad;
pub mod protocol;
pub mod routing;
pub mod safety;
pub mod timing;
pub mod transport;
pub mod types;
