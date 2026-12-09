//! Ranges, defaults and timings the contracts fix. Ranges are inclusive; a value outside one is `out_of_range`.

use std::ops::RangeInclusive;

/// Engine block (CORE-API section 1): 128 frames = 2.667 ms at 48 kHz.
pub const BLOCK_FRAMES: u32 = 128;

/// `set_send.db`: null..+10 (no lower bound but silence).
pub const SEND_MAX_DB: f32 = 10.0;
/// `set_master.db`: null..0.
pub const MASTER_MAX_DB: f32 = 0.0;
/// `tracks.set_group_level.db`: null..+6.
pub const GROUP_LEVEL_MAX_DB: f32 = 6.0;
/// `strip.set_fx_send.db`: null..+6 (CORE-API 11).
pub const FX_SEND_MAX_DB: f32 = 6.0;
/// `set_pan.pos`.
pub const PAN: RangeInclusive<f32> = -1.0..=1.0;
/// `more_me.step` is +1 or -1; per step "Me" sources +2 dB, every other send -1 dB, inside each range.
pub const MORE_ME_UP_DB: f32 = 2.0;
pub const MORE_ME_DOWN_DB: f32 = 1.0;

/// `safety.set` (CORE-API 5.3, 8).
pub const CEILING_DB: RangeInclusive<f32> = -12.0..=0.0;
pub const SAFE_START_DB: RangeInclusive<f32> = -40.0..=0.0;
pub const FADE_IN_MS: RangeInclusive<u32> = 500..=10_000;
/// "Fade all ears": every phone mix and monitor output to silence over this time.
pub const FADE_ALL_MS: u32 = 1000;

/// `house.set_delay.ms` (ROUTING section 3).
pub const HOUSE_DELAY_MS: RangeInclusive<f32> = 0.0..=100.0;
pub const HOUSE_DELAY_DEFAULT_MS: f32 = 8.0;
/// A house delay change while playing crossfades the old and new taps over this time.
pub const HOUSE_DELAY_FADE_MS: f32 = 20.0;
/// The `listen` output limiter (ROUTING section 2).
pub const LISTEN_CEILING_DB: f32 = -6.0;
/// A stereo source to a mono output is summed at this gain.
pub const STEREO_TO_MONO_DB: f32 = -3.0;
/// `device.block` choices (ROUTING section 1).
pub const DEVICE_BLOCKS: [u32; 3] = [64, 128, 256];

/// `tracks.set_stem.db`: null..+10 (CORE-API 11, 2026-11-30).
pub const STEM_LEVEL_MAX_DB: f32 = 10.0;
/// Most buses a song's stems play into (each group's ears and its house, click and guide; two channels apiece). The
/// engine's page frame holds this many, so `song.save` refuses a song that names more (CORE-API 11, review wave 1).
pub const SONG_BUSES: usize = 32;

/// `song.render_copy` (CORE-API 11, 2026-11-30 phase 6): the key move and the new tempo as a percent of the old;
/// not both neutral, else the copy is the same song.
pub const RENDER_SEMITONES: RangeInclusive<f32> = -6.0..=6.0;
pub const RENDER_TEMPO_PCT: RangeInclusive<f32> = 75.0..=125.0;

/// The pad (CORE-API 11, 2026-11-30): `pad.set {db}` null..0, `{fade_ms}` 500..15000; the defaults -12 dB and 5000 ms.
/// Its file loops with a 2 s equal-power overlap, and holds 6 to 120 s of 48 kHz audio.
pub const PAD_MAX_DB: f32 = 0.0;
pub const PAD_DB_DEFAULT: f32 = -12.0;
pub const PAD_FADE_MS: RangeInclusive<u32> = 500..=15_000;
pub const PAD_FADE_DEFAULT_MS: u32 = 5000;
pub const PAD_LOOP_OVERLAP_MS: u32 = 2000;
pub const PAD_SECONDS: RangeInclusive<u32> = 6..=120;

/// Spoken cues (CORE-API 11, 2026-11-30 player phase 5): `settings.set {player: {cues: {db}}}` null..0, -6 dB when a
/// show never set one; a word is at most 2 s of 48 kHz mono audio.
pub const CUE_MAX_DB: f32 = 0.0;
pub const CUE_DB_DEFAULT: f32 = -6.0;
pub const CUE_SECONDS: RangeInclusive<u32> = 0..=2;

/// Transport (SONG-PACKAGE section 4, CORE-API 5.2).
pub const SPLICE_FADE_MS: f32 = 5.0;
pub const STOP_RAMP_MS: f32 = 50.0;
/// `transport.stop {when: "fade"}`: every stem of the song to silence over its own length, then the transport stops
/// (CORE-API 11, 2026-11-27 wave 2). The length is 500..15000 ms; the show's setting `player.fade_ms` is the default
/// (CORE-API 11, 2026-11-30).
pub const FADE_OUT_MS: RangeInclusive<u32> = 500..=15_000;
/// The fade length of a show that never set one (CORE-API 11, 2026-11-30).
pub const FADE_OUT_DEFAULT_MS: u32 = 3000;
/// `transport.unfade`: back from the gain the fade reached to full, then the song plays on (CORE-API 11, 2026-11-30).
pub const UNFADE_MS: u32 = 500;
/// A setlist item's `transition_ms` (CORE-API 11, 2026-11-30): crossfade and overlap only.
pub const TRANSITION_MS: RangeInclusive<u32> = 500..=15_000;
/// The length of a crossfade or an overlap that names none (CORE-API 11, 2026-11-30).
pub const TRANSITION_DEFAULT_MS: u32 = 5000;
pub const COUNT_IN_BARS: RangeInclusive<u8> = 0..=2;
/// A setlist item id (SONG-PACKAGE 5): 1 to this many characters of `[a-z0-9-]`.
pub const ITEM_ID_MAX_CHARS: usize = 32;
pub const BPM: RangeInclusive<f64> = 20.0..=300.0;
pub const TS_DENOMINATORS: [u32; 4] = [2, 4, 8, 16];
/// `transport.click` (CORE-API 11, 2026-11-30 player phase 3): the click on its own, 2..12 beats to a bar, and the
/// tempo and bar length it starts with when it names none.
pub const CLICK_BEATS: RangeInclusive<u32> = 2..=12;
pub const CLICK_BPM_DEFAULT: f64 = 120.0;
pub const CLICK_BEATS_DEFAULT: u32 = 4;

/// MIDI (MIDI.md).
pub const MIDI_CHANNELS: RangeInclusive<u8> = 1..=16;
pub const MIDI_VALUE_MAX: u8 = 127;

/// Sign-in (CORE-API section 2).
pub const PIN_DIGITS: usize = 6;
pub const PIN_TRIES: u32 = 5;
pub const PIN_LOCKOUT_MS: u64 = 5 * 60 * 1000;
/// The band password (CORE-API 11): 1 to this many characters after trimming, no control characters.
pub const BAND_PASSWORD_MAX_CHARS: usize = 32;
/// `message.send.text`: 1 to this many characters after trimming (CORE-API 11, 2026-11-27 wave 3).
pub const MESSAGE_MAX_CHARS: usize = 80;
pub const TOKEN_BITS: u32 = 128;
/// A socket that sent no `ping` for this long is dropped and its seat freed.
pub const PING_TIMEOUT_MS: u64 = 6000;
/// `audio.ticket`: single use, bound to the musician.
pub const TICKET_TTL_MS: u64 = 30_000;
/// `routing.confirm` token: single use, for that exact patch.
pub const CONFIRM_TTL_MS: u64 = 60_000;
