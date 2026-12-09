//! Id aliases, the dB type and the id rule.

/// A level in dB; `None` is silence (CORE-API section 3: "levels are dB (float; silence is null)").
pub type Db = Option<f32>;
pub type SongId = String;
pub type StemId = String;
pub type SectionId = String;
/// A library stem group id (SONG-PACKAGE section 2).
pub type GroupId = String;
pub type SetlistId = String;
pub type MusicianId = String;

/// The only sample rate in v1 (CORE-API 1, SONG-PACKAGE 3, ROUTING 1). Positions are samples at this rate.
pub const SAMPLE_RATE: u32 = 48_000;

/// True for a library id (SONG-PACKAGE section 1: "lowercase kebab, ASCII"): words of [a-z0-9] joined by single '-'.
/// Musician ids follow the same rule (our reading; the server makes them).
pub fn is_kebab_id(s: &str) -> bool {
    !s.is_empty()
        && s.split('-').all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}
