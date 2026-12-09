//! What the engine reports.
use crate::backend::DeviceInfo;
use std::collections::BTreeMap;
use wl_core::midi::Cue;
use wl_core::types::{Alert, Db, DeviceStatus, GroupId, MusicianId, PadLive, Source, TransportInfo};

#[derive(Clone, Debug, PartialEq)]
pub enum EngineEvent {
    /// The `transport` push: on every change and 4 times a second while playing (CORE-API 5.4).
    Transport(TransportInfo),
    /// A MIDI cue at engine sample `sample` (MIDI.md 3); the server's MIDI thread sends it.
    Cue { sample: u64, cue: Cue },
    /// Levels, 15 times a second (CORE-API 11: the engineer's `meters` push; the server builds a phone's from it).
    Meters(Meters),
    /// Device opened, lost, or back (ROUTING 1). `info` is the open device.
    Device { status: DeviceStatus, info: Option<DeviceInfo> },
    /// The pad's key follows the song, and why it has no sound (CORE-API 11, 2026-11-30).
    Pad(PadLive),
    /// For every client (e.g. "device lost").
    Alert(Alert),
}

/// Peak levels (dBFS, null = silence) since the last reading (CORE-API 11, `meters`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meters {
    /// After each input strip, by input number (a stereo input: the louder side).
    pub inputs: BTreeMap<u32, Db>,
    /// Each library group in the house: after its house level and mute, before the house delay, by group id.
    pub groups: BTreeMap<GroupId, Db>,
    /// Each library group in the ears: every stem of the group, before the house level and mute (a phone's meters show
    /// these; CORE-API 11, 2026-11-30).
    pub group_sources: BTreeMap<GroupId, Db>,
    /// Click, guide, the effect returns and `house` (a phone's meters show them), by source.
    pub others: BTreeMap<Source, Db>,
    /// Each stem of the playing song, after its level (`tracks.set_stem`, CORE-API 11, 2026-11-30).
    pub stems: BTreeMap<String, Db>,
    /// Each device output, by output number.
    pub outputs: BTreeMap<u32, Db>,
    /// Each musician's mix after its limiter: [left, right].
    pub mixes: BTreeMap<MusicianId, [Db; 2]>,
    /// The most gain reduction each musician's limiter applied, dB (0 = none).
    pub limiter_gr: BTreeMap<MusicianId, f32>,
}
