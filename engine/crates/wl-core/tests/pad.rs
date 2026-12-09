//! The pad's key names (CORE-API 11, 2026-11-30): a song's `key` text and a `pad.set.key` value, read as one of the
//! twelve keys the pad files are named by.

use wl_core::pad::{is_follow, key_name, KEYS};

#[test]
fn a_song_key_text_names_one_of_the_twelve_keys_or_none() {
    let table: &[(&str, Option<&str>)] = &[
        // The plain names, as the WAV files are named.
        ("C", Some("C")),
        ("Db", Some("Db")),
        ("G", Some("G")),
        ("Bb", Some("Bb")),
        ("B", Some("B")),
        // A sharp reads as the flat above it, because the pad files use flats.
        ("F#", Some("Gb")),
        ("C#", Some("Db")),
        ("G#", Some("Ab")),
        ("A#", Some("Bb")),
        ("D#", Some("Eb")),
        ("B#", Some("C")),
        ("Cb", Some("B")),
        // A minor key uses its root.
        ("Am", Some("A")),
        ("Bbm", Some("Bb")),
        ("F#m", Some("Gb")),
        ("C# minor", Some("Db")),
        ("Emin", Some("E")),
        // A mode or a quality after the root names its root.
        ("C major", Some("C")),
        ("G major", Some("G")),
        ("BbMaj", Some("Bb")),
        // Spacing and case do not matter.
        ("  d ", Some("D")),
        ("ab", Some("Ab")),
        ("", None),
        ("   ", None),
        // Not a key.
        ("H", None),
        ("Gx", None),
        ("7", None),
        ("Dbb", None),
        ("Am7", None),
    ];
    for (text, want) in table {
        assert_eq!(key_name(text), *want, "key {text:?}");
    }
    // Every canonical name reads back as itself.
    for key in KEYS {
        assert_eq!(key_name(key), Some(key), "{key}");
    }
}

#[test]
fn follow_is_its_own_word_and_a_key_name_is_not_it() {
    assert!(is_follow("follow"));
    assert!(is_follow(" Follow "));
    assert!(!is_follow("C"));
    assert!(!is_follow("following"));
}
