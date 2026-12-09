//! Spoken cues (CORE-API 11, 2026-11-30 player phase 5): the words a pack holds, the one each section speaks, and the
//! table that resolves every song's sections off the audio thread.

use crate::transport::{Catalog, SongKey};
use crate::types::SectionKind;

/// The guide's duck at the cue bar's first beat: 50 ms to silence (CORE-API 11, 2026-11-30 player phase 5).
pub const CUE_DUCK_MS: u32 = 50;
/// A cancel, a newer press or the landing: the words fade and the guide comes back over this time.
pub const CUE_BACK_MS: u32 = 50;

/// The words a cue pack names its WAV files by, in the order the transport numbers them: the ten kinds (their MIDI
/// codes, `SectionKind::midi_code`), the numbers of second and later verses, and the beats of a bar's count.
pub const WORDS: [&str; 25] = [
    "intro",
    "verse",
    "pre_chorus",
    "chorus",
    "bridge",
    "interlude",
    "tag",
    "vamp",
    "outro",
    "custom",
    "verse-2",
    "verse-3",
    "verse-4",
    "verse-5",
    "verse-6",
    "verse-7",
    "verse-8",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
];

/// How many words a pack can hold: one per entry of `WORDS`.
pub const SLOTS: usize = WORDS.len();
/// The first `verse-2` slot.
const VERSE_2: usize = 10;
/// The first number slot (`"1"`).
const NUMBER_1: usize = 17;
/// A section the pack has no word for: it says nothing (CORE-API 11, 2026-11-30 player phase 5).
pub const NO_WORD: u8 = u8::MAX;
/// The words a pack has a WAV for, by slot.
pub type Present = [bool; SLOTS];

/// The slot of a beat's number, 1 to 8: the beats after the eighth of a long bar say nothing.
pub fn number_slot(beat: u32) -> Option<u8> {
    (1..=8).contains(&beat).then(|| (NUMBER_1 + beat as usize - 1) as u8)
}

/// The first number in a section's label ("Verse 2" is 2), if it has one.
fn label_number(label: &str) -> Option<u32> {
    let start = label.find(|c: char| c.is_ascii_digit())?;
    let digits: String = label[start..].chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The slot of the word a section speaks: the numbered verse when the pack has it and its label names the number
/// ("Verse 2" is `verse-2`), else its kind's word; None when the pack has no such word (CORE-API 11, 2026-11-30 player
/// phase 5).
pub fn section_slot(kind: SectionKind, label: &str, present: &Present) -> Option<u8> {
    let verse = label_number(label).filter(|n| kind == SectionKind::Verse && (2..=8).contains(n));
    verse
        .map(|n| VERSE_2 + n as usize - 2)
        .filter(|&slot| present[slot])
        .or_else(|| Some(kind.midi_code() as usize).filter(|&slot| present[slot]))
        .map(|slot| slot as u8)
}

/// The word every section of every song speaks, by the catalog's song order and the song's section order (CORE-API 11,
/// 2026-11-30 player phase 5). Built off the audio thread from the catalog and the pack, and swapped with them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CueWordTable {
    songs: Vec<Box<[u8]>>,
}

impl CueWordTable {
    pub fn new(catalog: &Catalog, present: &Present) -> CueWordTable {
        CueWordTable {
            songs: catalog
                .songs
                .iter()
                .map(|song| {
                    song.song
                        .sections
                        .iter()
                        .map(|section| section_slot(section.kind, &section.label, present).unwrap_or(NO_WORD))
                        .collect()
                })
                .collect(),
        }
    }

    /// The word of one section: `NO_WORD` for an unknown song or section.
    pub fn word(&self, song: SongKey, section: usize) -> u8 {
        self.songs.get(song.0 as usize).and_then(|sections| sections.get(section)).copied().unwrap_or(NO_WORD)
    }
}
