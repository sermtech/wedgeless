//! The pad (CORE-API 11, 2026-11-30): its twelve key names, and the key a song names. The files are
//! `<library>/pads/<pad_id>/<key>.wav`, one per key in `KEYS` (a missing key is allowed).

/// The twelve keys a pad folder names its WAV files by: the flat names, in order (CORE-API 11, 2026-11-30).
pub const KEYS: [&str; 12] = ["C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B"];

/// `pad.set {key: "follow"}`: the key of the playing song, else the ready one's.
pub const FOLLOW: &str = "follow";

/// True for `"follow"` (whatever its case and spacing), the one word `pad.set.key` takes beside a key name.
pub fn is_follow(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case(FOLLOW)
}

/// The key a song's `key` text or a `pad.set.key` name stands for: one of `KEYS`; sharps read as the flat at the same
/// pitch (the files use flats), a minor key or a quality uses its root ("Am" is A, "C major" is C), and spacing or
/// case does not matter. None when the text names no key ("", "H", "Am7", "Gx").
pub fn key_name(text: &str) -> Option<&'static str> {
    let (pitch, rest) = root(text.trim())?;
    let quality = rest.trim().to_ascii_lowercase();
    let named = quality.is_empty() || matches!(quality.as_str(), "m" | "min" | "minor" | "maj" | "major");
    named.then(|| key_at(pitch))
}

/// The root note a key's text starts with, in semitones from C (an accidental may take it just outside 0..11), and the
/// text after it; None when it starts with no note letter.
pub fn root(text: &str) -> Option<(i32, &str)> {
    let mut chars = text.chars();
    let pitch = match chars.next()?.to_ascii_uppercase() {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let rest = chars.as_str();
    if let Some(sharp) = rest.strip_prefix('#') {
        Some((pitch + 1, sharp))
    } else if let Some(flat) = rest.strip_prefix('b') {
        Some((pitch - 1, flat))
    } else {
        Some((pitch, rest))
    }
}

/// The name in `KEYS` of a pitch in semitones from C, whatever its octave.
pub fn key_at(pitch: i32) -> &'static str {
    KEYS[pitch.rem_euclid(12) as usize]
}
