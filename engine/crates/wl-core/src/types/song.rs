//! Songs, the library's stem groups and setlists (SONG-PACKAGE sections 2, 3, 5). Rules: `crate::library`.
use super::ids::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// `songs/<song_id>/song.json`, schema 1 (SONG-PACKAGE section 3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Song {
    pub schema: u32,
    pub id: SongId,
    pub title: String,
    /// May be "".
    pub artist: String,
    /// Display only in v1.
    pub key: Option<String>,
    /// Always 48000 in v1.
    pub sample_rate: u32,
    /// Every stem has exactly this length.
    pub length_samples: u64,
    /// Bar 1, beat 1.
    pub first_downbeat_sample: u64,
    pub tempo_map: Vec<TempoEntry>,
    pub stems: Vec<Stem>,
    /// Sorted by start, no overlaps; may be empty until marked.
    pub sections: Vec<Section>,
    pub midi: SongMidi,
    pub source: SongSource,
    /// The song's arrangements, in the order the desk lists them (CORE-API 11, 2026-11-30 player phase 5); none by
    /// default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arrangements: Vec<Arrangement>,
}

/// One tempo segment; it starts ON a bar line of the segment before it (SONG-PACKAGE 3-4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TempoEntry {
    pub at_sample: u64,
    /// Beats of the time-signature denominator per minute (6/8 at 120 = 120 eighth notes a minute); 20..300.
    pub bpm: f64,
    pub ts: TimeSig,
}

/// A time signature, written `[num, den]`; den is 2, 4, 8 or 16.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeSig(pub u32, pub u32);

impl TimeSig {
    pub fn num(self) -> u32 {
        self.0
    }
    pub fn den(self) -> u32 {
        self.1
    }
}

/// One stem file of a song.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stem {
    pub id: StemId,
    /// File name under `songs/<song_id>/stems/`.
    pub file: String,
    pub name: String,
    /// 1 or 2.
    pub channels: u8,
    /// `None` = not recognised: needs review before the song can be saved (SONG-PACKAGE 1).
    pub role: Option<StemRole>,
    /// A library.json group id; `None` for click, guide and role-less stems.
    pub group: Option<GroupId>,
    /// dB up to +10; minus infinity is silence, `null` in the document (CORE-API 11, 2026-12-01).
    #[serde(deserialize_with = "super::serde_util::db_or_silence")]
    pub default_db: f32,
    pub pan: f32,
    /// Whether this stem feeds its group on the house outputs; always false for click and guide.
    pub house: bool,
    /// Starts the stem silent (SONG-PACKAGE 3); `tracks.set_stem` changes it live and `tracks.keep_stems` saves it
    /// (CORE-API 11, 2026-11-30).
    #[serde(default, skip_serializing_if = "super::serde_util::is_false")]
    pub mute: bool,
}

/// `stem.role` (SONG-PACKAGE section 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StemRole {
    Click,
    Guide,
    Drums,
    Percussion,
    Bass,
    Keys,
    Synth,
    Guitar,
    Vocals,
    Pad,
    Fx,
    Other,
}

/// A stem's live level and mute (`state.stem_levels`, CORE-API 11, 2026-11-30): what differs from the song.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StemLevel {
    pub db: Db,
    pub mute: bool,
}

/// A marked part of a song: `start_sample < end_sample <= length_samples`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub id: SectionId,
    pub kind: SectionKind,
    pub label: String,
    pub start_sample: u64,
    pub end_sample: u64,
}

/// One arrangement: the blocks a setlist item plays, in order (CORE-API 11, 2026-11-30 player phase 5). `id` is 1
/// to 32 characters of `[a-z0-9-]` and unique in the song; block ids are unique in the arrangement and kept for good.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Arrangement {
    pub id: String,
    pub name: String,
    /// At least one block.
    pub blocks: Vec<ArrangementBlock>,
}

/// One block of an arrangement: a section, trimmed on bar lines (1-based and inclusive, inside the section), played
/// `early_beats` beats early when it keeps a pickup (CORE-API 11, 2026-11-30 player phase 5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArrangementBlock {
    pub id: String,
    pub section_id: SectionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_bar: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_bar: Option<u32>,
    /// 0..4; 0 (absent) splices on the line.
    #[serde(default, skip_serializing_if = "super::serde_util::is_zero_u8")]
    pub early_beats: u8,
}

/// `section.kind` (SONG-PACKAGE section 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionKind {
    Intro,
    Verse,
    PreChorus,
    Chorus,
    Bridge,
    Interlude,
    Tag,
    Vamp,
    Outro,
    Custom,
}

impl SectionKind {
    /// The kind code MIDI out sends (MIDI.md section 3): intro 0, verse 1, ... custom 9.
    pub fn midi_code(self) -> u8 {
        match self {
            SectionKind::Intro => 0,
            SectionKind::Verse => 1,
            SectionKind::PreChorus => 2,
            SectionKind::Chorus => 3,
            SectionKind::Bridge => 4,
            SectionKind::Interlude => 5,
            SectionKind::Tag => 6,
            SectionKind::Vamp => 7,
            SectionKind::Outro => 8,
            SectionKind::Custom => 9,
        }
    }
}

/// `song.midi` (MIDI.md section 3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SongMidi {
    /// 0..127; `None` = send the setlist index instead.
    pub program: Option<u8>,
}

/// `song.source`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SongSource {
    pub kind: SongSourceKind,
    pub from: String,
    /// ISO date.
    pub imported_at: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SongSourceKind {
    Import,
}

/// `library.json`: the fixed stem-group list for the whole library (SONG-PACKAGE section 2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Library {
    pub schema: u32,
    pub groups: Vec<StemGroup>,
}

/// One stem group; the patch routes it as `grp:<id>`. Renamable; an id in use cannot be removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StemGroup {
    pub id: GroupId,
    pub name: String,
}

/// `setlists/<setlist_id>.json`, schema 1 (SONG-PACKAGE section 5). Indexes are 0-based.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Setlist {
    pub schema: u32,
    pub id: SetlistId,
    pub name: String,
    pub items: Vec<SetlistItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetlistItem {
    /// 1 to 32 characters `[a-z0-9-]`, unique in the list; a row keeps it when it moves or its song changes
    /// (SONG-PACKAGE 5). Missing in an older file: the server fills it (`Setlist::fill_item_ids`).
    #[serde(default)]
    pub id: String,
    pub song_id: SongId,
    /// 0, 1 or 2.
    pub count_in_bars: u8,
    pub start_section: Option<SectionId>,
    pub transition: Transition,
    /// `crossfade` and `overlap` only: the transition's length, 500..15000 ms; absent = 5000 (CORE-API 11,
    /// 2026-11-30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition_ms: Option<u32>,
    /// The item ends at this section's END instead of the song's (CORE-API 11, 2026-11-30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_section: Option<SectionId>,
    /// Null (absent) plays the recording as it is; else the song's arrangement whose blocks play in order
    /// (CORE-API 11, 2026-11-30 player phase 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arrangement_id: Option<String>,
    pub notes: String,
}

impl SetlistItem {
    /// The row uses a value a schema 1 file cannot hold (CORE-API 11, 2026-11-30).
    pub fn needs_schema_2(&self) -> bool {
        self.transition.needs_schema_2()
            || self.transition_ms.is_some()
            || self.end_section.is_some()
            || self.arrangement_id.is_some()
    }
}

impl Setlist {
    /// The schema the list needs when it is written: 2 as soon as a row uses a value a schema 1 file cannot hold
    /// (CORE-API 11, 2026-11-30).
    pub fn schema_needed(&self) -> u32 {
        if self.items.iter().any(SetlistItem::needs_schema_2) { 2 } else { 1 }
    }

    /// The list as it is written: its rows' ids filled in and the schema they need (CORE-API 11, 2026-11-30).
    pub fn as_saved(&self) -> Setlist {
        let mut saved = self.clone();
        saved.fill_item_ids();
        saved.schema = saved.schema.max(saved.schema_needed());
        saved
    }

    /// Gives every item without an id one `i<n>` by position, skipping the ids in use (SONG-PACKAGE 5: the server
    /// does this when it reads or saves a list).
    pub fn fill_item_ids(&mut self) {
        let mut used: BTreeSet<String> = self.items.iter().filter(|i| !i.id.is_empty()).map(|i| i.id.clone()).collect();
        for (index, item) in self.items.iter_mut().enumerate() {
            if !item.id.is_empty() {
                continue;
            }
            let mut n = index + 1;
            while used.contains(&format!("i{n}")) {
                n += 1;
            }
            item.id = format!("i{n}");
            used.insert(item.id.clone());
        }
    }
}

/// What happens when a setlist item ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transition {
    /// Wait for play.
    Stop,
    /// Start the next item when this one ends.
    AutoNext,
    /// The next item starts `transition_ms` before this one ends and the two crossfade (equal power; CORE-API 11,
    /// 2026-11-30).
    Crossfade,
    /// Both play at full level and the next item starts as this one reaches its end (CORE-API 11, 2026-11-30).
    Overlap,
    /// The tracks end and the click goes on from the song's last grid (CORE-API 11, 2026-11-30 player phase 3).
    ClickOn,
}

impl Transition {
    /// A row end that starts the next item while this one still plays (CORE-API 11, 2026-11-30).
    pub fn fades(self) -> bool {
        matches!(self, Transition::Crossfade | Transition::Overlap)
    }

    /// The value a schema 1 file cannot hold, so the list is written with `schema: 2` (CORE-API 11, 2026-11-30).
    pub fn needs_schema_2(self) -> bool {
        !matches!(self, Transition::Stop | Transition::AutoNext)
    }
}
