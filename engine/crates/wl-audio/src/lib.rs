//! The Wedgeless real-time engine (CORE-API sections 1, 6, 7, 8; ROUTING; SONG-PACKAGE 4).
//!
//! One engine per process; it is the only code that touches the audio device. Inside: device input -> input strips
//! (wl-dsp, shared by every mix) -> one mix per musician (sends, pan, master, safety envelope, phone bus: tone
//! EQ then limiter at the musician's ceiling) -> phone packets and monitor outputs; song stems via the transport ->
//! groups -> house outputs (delayed by the house delay), click/guide -> ears only; the solo bus -> listen outputs.
//! 48 kHz, f32, engine block 128 frames whatever the device's callback size.
//!
//! Threads: the audio thread (the backend's callback) never blocks, allocates or does I/O (core.rs). A control
//! thread takes `EngineCommand`s, prepares them (chains, gain tables, routing) and hands them to the audio thread
//! over lock-free queues, and keeps a mirror of the transport for pushes, MIDI cues and replies (control.rs). A
//! stem reader thread streams song stems from disk into a page pool (stems.rs). A packet thread turns mix blocks
//! into phone packets (packets.rs). The pad's WAVs and the cue pack's words are read by the control thread (pad.rs,
//! cue.rs).
//!
//! The server holds the authoritative state (mixes, patch, safety) and sends the engine resolved values; the one
//! thing the engine decides is the transport, because it must be sample-exact, so transport commands are answered
//! by the engine (`busy`, `not_playing`, `not_found`).

mod backend;
mod clock;
mod command;
mod cue;
mod config;
mod consts;
mod control;
mod core;
mod cpal_backend;
mod dsp;
mod error;
mod event;
mod handle;
mod msg;
mod packets;
mod pad;
mod probe;
mod ramp;
mod stems;
mod timer_backend;

pub use backend::{AudioBackend, AudioCallback, AudioIo, DeviceFault, DeviceInfo, DeviceListing, FaultCallback, NullBackend, NullDriver, OpenTarget};
pub use clock::server_time_us;
pub use command::{EngineCommand, Reply, ReplyRx};
pub use config::EngineConfig;
pub use cpal_backend::{CpalBackend, CpalStats};
pub use error::EngineError;
pub use event::{EngineEvent, Meters};
pub use handle::{spawn_engine, EngineHandle};
pub use probe::{probe_child, ProbeCommand};
pub use timer_backend::{TimerBackend, TIMER_DEVICE_NAME};
