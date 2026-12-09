//! Fixed sizes. Everything the audio thread touches is allocated to these sizes before it runs.

/// The engine block (CORE-API 1): 128 frames at 48 kHz.
pub(crate) const BLOCK: usize = 128;
pub(crate) const RATE: u32 = 48_000;
/// Device channels the engine uses (an X32 over X-USB has 32 x 32); channels past these are silent.
pub(crate) const MAX_IN: usize = 64;
pub(crate) const MAX_OUT: usize = 64;
/// Library stem groups (`grp:<id>`); library.json has 8 by default.
pub(crate) const MAX_GROUPS: usize = 16;
pub(crate) const MAX_MUSICIANS: usize = 32;
pub(crate) const MAX_SOLOS: usize = 16;

/// Source table of every mix: `in:n` at n - 1, then the groups, click, guide, the two effect returns and `house`.
pub(crate) const SRC_GROUP0: usize = MAX_IN;
pub(crate) const SRC_CLICK: usize = MAX_IN + MAX_GROUPS;
pub(crate) const SRC_GUIDE: usize = SRC_CLICK + 1;
pub(crate) const SRC_FX0: usize = SRC_CLICK + 2;
/// The `house` source: the sum of every group after its house level.
pub(crate) const SRC_HOUSE: usize = SRC_FX0 + 2;
/// The soloed stem of the playing song (`solo.set {source: "stem:<id>"}`), before its level: the listen bus only
/// (CORE-API 11, 2026-11-30).
pub(crate) const SRC_STEM: usize = SRC_HOUSE + 1;
pub(crate) const MAX_SOURCES: usize = SRC_STEM + 1;

/// Meters at 15 Hz: one reading every 25 blocks (3200 frames).
pub(crate) const METER_BLOCKS: u32 = 25;
/// A device input sample is held at this (12 dB over full scale).
pub(crate) const INPUT_MAX: f32 = 4.0;
/// The device adapter works in pieces of at most this many frames.
pub(crate) const CHUNK: usize = 1024;
/// Blocks that cover the 50 ms stop ramp (2400 frames) and its last marker.
pub(crate) const STOP_BLOCKS: usize = 2400 / BLOCK + 2;
/// Shutdown ramps every output out over 50 ms.
pub(crate) const FADE_OUT_FRAMES: u32 = 2400;
/// `tracks.set_stem`: a level down or a mute ramps over 10 ms, a level up or an un-mute over 250 ms (CORE-API 11,
/// 2026-11-30).
pub(crate) const STEM_DOWN_FRAMES: u32 = RATE * 10 / 1000;
pub(crate) const STEM_UP_FRAMES: u32 = RATE * 250 / 1000;
/// The pad (CORE-API 11, 2026-11-30): its file loops with this much of its tail crossfading into its head, and its
/// level ramps like a stem's (50 ms down, 250 ms up).
pub(crate) const PAD_LOOP_OVERLAP: usize = RATE as usize * 2;
pub(crate) const PAD_DOWN_FRAMES: u32 = RATE * 50 / 1000;
pub(crate) const PAD_UP_FRAMES: u32 = RATE * 250 / 1000;
/// The spoken cues' level (CORE-API 11, 2026-11-30 player phase 5) ramps like a stem's.
pub(crate) const CUE_DOWN_FRAMES: u32 = RATE * 50 / 1000;
pub(crate) const CUE_UP_FRAMES: u32 = RATE * 250 / 1000;
/// An effect with no send for this long (12 s, longer than any reverb tail) stops being processed.
pub(crate) const FX_IDLE_BLOCKS: u32 = 12 * RATE / BLOCK as u32;
/// A stereo source to a mono output is summed at -3 dB (ROUTING 2).
pub(crate) const MONO_SUM: f32 = 0.707_945_8;

pub(crate) fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// A peak as dBFS; silence is null (CORE-API 3).
pub(crate) fn peak_db(peak: f32) -> Option<f32> {
    (peak > 0.0 && peak.is_finite()).then(|| 20.0 * peak.log10())
}
