//! Rules for song.json, setlists and library.json (SONG-PACKAGE sections 1-5). The server checks a song on
//! `song.save` and on import, a setlist on `setlist.save`, a group list on `library.set_groups`.

use crate::timing::Timeline;
use crate::types::{
    is_kebab_id, ErrorCode, GroupId, Library, SectionId, Setlist, Song, StemGroup, StemId, StemRole, SAMPLE_RATE,
};
use crate::types::limits::{COUNT_IN_BARS, ITEM_ID_MAX_CHARS, PAN, SONG_BUSES, STEM_LEVEL_MAX_DB, TRANSITION_MS};
use std::collections::BTreeSet;

/// The first rule a song breaks.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SongProblem {
    #[error("schema must be 1")]
    Schema,
    #[error("id {0:?} is not lowercase kebab ASCII")]
    BadId(String),
    #[error("sample_rate must be 48000")]
    SampleRate,
    #[error("length_samples must be above 0")]
    EmptyLength,
    #[error("tempo map: {0}")]
    TempoMap(String),
    #[error("a song needs at least one stem")]
    NoStems,
    #[error("stem {stem}: channels must be 1 or 2")]
    Channels { stem: StemId },
    #[error("stem id {stem} is used twice")]
    DuplicateStem { stem: StemId },
    #[error("stem {stem}: its level {db} dB is above +10")]
    StemLevel { stem: StemId, db: f32 },
    #[error("stem {stem}: its pan {pan} is outside -1..1")]
    StemPan { stem: StemId, pan: f32 },
    #[error("stem {stem}: click and guide stems must have house false and group null")]
    ClickOrGuideRouted { stem: StemId },
    #[error("stem {stem}: group {group:?} is not in library.json")]
    UnknownGroup { stem: StemId, group: GroupId },
    #[error("stem {stem}: a stem with a role needs a group")]
    MissingGroup { stem: StemId },
    #[error("stems without a role: {stems:?}")]
    NeedsReview { stems: Vec<StemId> },
    #[error("the song names {buses} stem buses, one per group ears and house, click and guide: at most {max} play")]
    TooManyBuses { buses: usize, max: usize },
    #[error("sections {first} and {second} overlap or are out of order")]
    SectionsOverlap { first: SectionId, second: SectionId },
    #[error("section {section}: must have start < end inside 0..length_samples")]
    SectionRange { section: SectionId },
    #[error("section id {section} is used twice")]
    DuplicateSection { section: SectionId },
    #[error("midi.program must be 0..127")]
    Program,
    #[error("arrangement {arrangement:?}: id is not 1 to 32 characters of [a-z0-9-]")]
    BadArrangementId { arrangement: String },
    #[error("arrangement {arrangement:?} is used twice")]
    DuplicateArrangement { arrangement: String },
    #[error("arrangement {arrangement:?} has no blocks")]
    EmptyArrangement { arrangement: String },
    #[error("arrangement {arrangement:?} block {block:?}: id is not 1 to 32 characters of [a-z0-9-]")]
    BadBlockId { arrangement: String, block: String },
    #[error("arrangement {arrangement:?} block {block:?} is used twice")]
    DuplicateBlock { arrangement: String, block: String },
    #[error("arrangement {arrangement:?} block {block:?}: section {section:?} is not in the song")]
    UnknownBlockSection { arrangement: String, block: String, section: SectionId },
    #[error("arrangement {arrangement:?} block {block:?}: bars are 1-based and inside the section")]
    BlockBars { arrangement: String, block: String },
    #[error("arrangement {arrangement:?} block {block:?}: early_beats must be 0..4")]
    EarlyBeats { arrangement: String, block: String },
}

impl SongProblem {
    /// The error code `song.save` answers with: `needs_review` for role-less stems, `not_found` for a section the
    /// song does not have, `out_of_range` for bad bars, an early offset, a stem's level or its pan, else `bad_message`
    /// (CORE-API 11, 2026-11-30 player phase 5, 2026-12-01).
    pub fn code(&self) -> ErrorCode {
        match self {
            SongProblem::NeedsReview { .. } => ErrorCode::NeedsReview,
            SongProblem::UnknownBlockSection { .. } => ErrorCode::NotFound,
            SongProblem::BlockBars { .. }
            | SongProblem::EarlyBeats { .. }
            | SongProblem::StemLevel { .. }
            | SongProblem::StemPan { .. } => ErrorCode::OutOfRange,
            _ => ErrorCode::BadMessage,
        }
    }
}

/// The id of a setlist item, an arrangement or a block: 1 to `ITEM_ID_MAX_CHARS` characters of `[a-z0-9-]`.
fn is_item_id(id: &str) -> bool {
    id.len() <= ITEM_ID_MAX_CHARS && is_kebab_id(id)
}

/// Allowed but shown in the editor (SONG-PACKAGE section 3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SongWarning {
    /// A section start that is not on a bar line.
    SectionOffBar { section: SectionId },
}

/// Checks every song.json rule against the library's groups (SONG-PACKAGE 1-3; tempo map rules as in
/// `crate::timing::Timeline::new`). Ok carries the editor warnings. Role-less stems are reported last
/// (`NeedsReview`, listing every one), so a song that also breaks another rule reports that rule; a role-less
/// stem is never checked for house or group (it needs a role first).
///
/// Fixtures: song-valid passes; song-invalid-click-to-house gives `ClickOrGuideRouted`; song-invalid-sections-overlap
/// gives `SectionsOverlap`; song-invalid-unknown-group gives `UnknownGroup` (`gtr`); song-needs-review gives
/// `NeedsReview` (stem `cl`) and nothing else.
pub fn check_song(song: &Song, library: &Library) -> Result<Vec<SongWarning>, SongProblem> {
    if song.schema != 1 {
        return Err(SongProblem::Schema);
    }
    if !is_kebab_id(&song.id) {
        return Err(SongProblem::BadId(song.id.clone()));
    }
    if song.sample_rate != SAMPLE_RATE {
        return Err(SongProblem::SampleRate);
    }
    if song.length_samples == 0 {
        return Err(SongProblem::EmptyLength);
    }
    let timeline = Timeline::build(song).map_err(SongProblem::TempoMap)?;
    if song.stems.is_empty() {
        return Err(SongProblem::NoStems);
    }
    let mut stem_ids = BTreeSet::new();
    let mut review = Vec::new();
    for stem in &song.stems {
        let id = || stem.id.clone();
        if stem.channels != 1 && stem.channels != 2 {
            return Err(SongProblem::Channels { stem: id() });
        }
        if !stem_ids.insert(stem.id.as_str()) {
            return Err(SongProblem::DuplicateStem { stem: id() });
        }
        // null (silence) to +10, as `tracks.set_stem` (CORE-API 11, 2026-12-01).
        if stem.default_db.is_nan() || stem.default_db > STEM_LEVEL_MAX_DB {
            return Err(SongProblem::StemLevel { stem: id(), db: stem.default_db });
        }
        if !PAN.contains(&stem.pan) {
            return Err(SongProblem::StemPan { stem: id(), pan: stem.pan });
        }
        match stem.role {
            None => review.push(id()),
            Some(StemRole::Click | StemRole::Guide) => {
                if stem.house || stem.group.is_some() {
                    return Err(SongProblem::ClickOrGuideRouted { stem: id() });
                }
            }
            Some(_) => match &stem.group {
                None => return Err(SongProblem::MissingGroup { stem: id() }),
                Some(g) if !library.groups.iter().any(|x| &x.id == g) => {
                    return Err(SongProblem::UnknownGroup { stem: id(), group: g.clone() });
                }
                Some(_) => {}
            },
        }
    }
    let mut section_ids = BTreeSet::new();
    for s in &song.sections {
        if s.start_sample >= s.end_sample || s.end_sample > song.length_samples {
            return Err(SongProblem::SectionRange { section: s.id.clone() });
        }
        if !section_ids.insert(s.id.as_str()) {
            return Err(SongProblem::DuplicateSection { section: s.id.clone() });
        }
    }
    for pair in song.sections.windows(2) {
        let (first, second) = (&pair[0], &pair[1]);
        if second.start_sample < first.end_sample {
            return Err(SongProblem::SectionsOverlap { first: first.id.clone(), second: second.id.clone() });
        }
    }
    if song.midi.program.is_some_and(|p| p > 127) {
        return Err(SongProblem::Program);
    }
    // Arrangements (CORE-API 11, 2026-11-30 player phase 5): ids, blocks that name a section the song has, bars that
    // trim to something inside it, and an early offset of 0..4 beats.
    let mut arrangement_ids = BTreeSet::new();
    for arrangement in &song.arrangements {
        let id = arrangement.id.clone();
        if !is_item_id(&id) {
            return Err(SongProblem::BadArrangementId { arrangement: id });
        }
        if !arrangement_ids.insert(arrangement.id.as_str()) {
            return Err(SongProblem::DuplicateArrangement { arrangement: id });
        }
        if arrangement.blocks.is_empty() {
            return Err(SongProblem::EmptyArrangement { arrangement: id });
        }
        let mut block_ids = BTreeSet::new();
        for block in &arrangement.blocks {
            if !is_item_id(&block.id) {
                return Err(SongProblem::BadBlockId { arrangement: id, block: block.id.clone() });
            }
            if !block_ids.insert(block.id.as_str()) {
                return Err(SongProblem::DuplicateBlock { arrangement: id, block: block.id.clone() });
            }
            let Some(section) = song.sections.iter().find(|s| s.id == block.section_id) else {
                return Err(SongProblem::UnknownBlockSection {
                    arrangement: id,
                    block: block.id.clone(),
                    section: block.section_id.clone(),
                });
            };
            if block.early_beats > 4 {
                return Err(SongProblem::EarlyBeats { arrangement: id, block: block.id.clone() });
            }
            // Bars are 1-based and inside the section, and they leave something to play.
            let bars = timeline.bars_in(section.start_sample, section.end_sample);
            let from = block.from_bar.unwrap_or(1);
            let to = block.to_bar.unwrap_or(bars);
            if from < 1 || to < from || from > bars || to > bars {
                return Err(SongProblem::BlockBars { arrangement: id, block: block.id.clone() });
            }
        }
    }
    // The buses the stems play into: a group's ears and its house are one each, click and guide are one each. The
    // engine's page frame holds `SONG_BUSES` of them (two channels apiece, so a rest bus per target), and a song with
    // more would lose a monitor feed: it is refused here instead (CORE-API 11; review wave 1, finding 4).
    let mut buses = BTreeSet::new();
    for stem in &song.stems {
        let bus = match stem.role {
            None => continue,
            Some(StemRole::Click) => (0u8, "", false),
            Some(StemRole::Guide) => (1u8, "", false),
            Some(_) => (2u8, stem.group.as_deref().unwrap_or_default(), stem.house),
        };
        buses.insert(bus);
    }
    if buses.len() > SONG_BUSES {
        return Err(SongProblem::TooManyBuses { buses: buses.len(), max: SONG_BUSES });
    }
    if !review.is_empty() {
        return Err(SongProblem::NeedsReview { stems: review });
    }
    Ok(song
        .sections
        .iter()
        .filter(|s| !timeline.is_bar_line(s.start_sample))
        .map(|s| SongWarning::SectionOffBar { section: s.id.clone() })
        .collect())
}

/// The default library.json (SONG-PACKAGE section 2): drums, percussion, bass, keys, guitars, bgv, pads, other.
/// Equal to fixture library-valid.json.
pub fn default_library() -> Library {
    let groups = [
        ("drums", "Drums"),
        ("percussion", "Percussion"),
        ("bass", "Bass"),
        ("keys", "Keys"),
        ("guitars", "Guitars"),
        ("bgv", "Backing vocals"),
        ("pads", "Pads and FX"),
        ("other", "Other"),
    ];
    Library {
        schema: 1,
        groups: groups.iter().map(|(id, name)| StemGroup { id: id.to_string(), name: name.to_string() }).collect(),
    }
}

/// The first rule a setlist breaks.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SetlistProblem {
    #[error("schema must be 1 or 2")]
    Schema,
    #[error("id {0:?} is not lowercase kebab ASCII")]
    BadId(String),
    #[error("item {index}: id {id:?} is not 1 to 32 characters of [a-z0-9-]")]
    BadItemId { index: usize, id: String },
    #[error("item {index}: id {id:?} is used twice")]
    DuplicateItemId { index: usize, id: String },
    #[error("item {index}: count_in_bars must be 0, 1 or 2")]
    CountIn { index: usize },
    #[error("item {index}: song {song_id} is not in the library")]
    UnknownSong { index: usize, song_id: String },
    #[error("item {index}: section {section} is not in song {song_id}")]
    UnknownSection { index: usize, song_id: String, section: SectionId },
    #[error("item {index}: transition_ms must be 500..15000")]
    TransitionMs { index: usize },
    #[error("item {index}: transition_ms is only for crossfade and overlap")]
    TransitionMsWithoutFade { index: usize },
    #[error("item {index}: the list uses a value a schema 1 file cannot hold")]
    NeedsSchema2 { index: usize },
    #[error("item {index}: end_section {section} is not in song {song_id}")]
    UnknownEndSection { index: usize, song_id: String, section: SectionId },
    #[error("item {index}: arrangement {arrangement:?} is not in song {song_id}")]
    UnknownArrangement { index: usize, song_id: String, arrangement: String },
    #[error("item {index}: an item with an arrangement ends with its last block, never at a section")]
    EndSectionWithArrangement { index: usize },
    #[error("item {index}: start_section {section} is not a section of the arrangement's blocks")]
    StartSectionOfNoBlock { index: usize, section: SectionId },
    #[error("item {index}: end_section {section} ends at or before the item starts")]
    EndSectionNotAfterStart { index: usize, section: SectionId },
}

/// Checks setlist rules (SONG-PACKAGE section 5); `song` looks a song up by id in the library. Fixture:
/// setlist-valid passes when both its songs exist. An item id is 1 to 32 characters `[a-z0-9-]` and unique in the
/// list; the server fills a missing one before it checks (`Setlist::fill_item_ids`).
pub fn check_setlist<'a>(setlist: &Setlist, song: impl Fn(&str) -> Option<&'a Song>) -> Result<(), SetlistProblem> {
    if setlist.schema != 1 && setlist.schema != 2 {
        return Err(SetlistProblem::Schema);
    }
    if !is_kebab_id(&setlist.id) {
        return Err(SetlistProblem::BadId(setlist.id.clone()));
    }
    let mut item_ids = BTreeSet::new();
    for (index, item) in setlist.items.iter().enumerate() {
        if !is_item_id(&item.id) {
            return Err(SetlistProblem::BadItemId { index, id: item.id.clone() });
        }
        if !item_ids.insert(item.id.as_str()) {
            return Err(SetlistProblem::DuplicateItemId { index, id: item.id.clone() });
        }
        if !COUNT_IN_BARS.contains(&item.count_in_bars) {
            return Err(SetlistProblem::CountIn { index });
        }
        let found = song(&item.song_id)
            .ok_or_else(|| SetlistProblem::UnknownSong { index, song_id: item.song_id.clone() })?;
        if let Some(section) = &item.start_section {
            if !found.sections.iter().any(|s| &s.id == section) {
                return Err(SetlistProblem::UnknownSection {
                    index,
                    song_id: item.song_id.clone(),
                    section: section.clone(),
                });
            }
        }
        // A transition's length is 500..15000 ms and belongs to `crossfade` and `overlap` only (CORE-API 11,
        // 2026-11-30).
        match item.transition_ms {
            Some(_) if !item.transition.fades() => {
                return Err(SetlistProblem::TransitionMsWithoutFade { index });
            }
            Some(ms) if !TRANSITION_MS.contains(&ms) => return Err(SetlistProblem::TransitionMs { index }),
            _ => {}
        }
        if let Some(section) = &item.end_section {
            let Some(end) = found.sections.iter().find(|s| &s.id == section) else {
                return Err(SetlistProblem::UnknownEndSection {
                    index,
                    song_id: item.song_id.clone(),
                    section: section.clone(),
                });
            };
            // An item that ends at or before it starts would skip itself at its first sample: the save refuses it
            // (CORE-API 11, 2026-12-01).
            let start = item
                .start_section
                .as_ref()
                .and_then(|id| found.sections.iter().find(|s| &s.id == id))
                .map_or(0, |s| s.start_sample);
            if end.end_sample <= start {
                return Err(SetlistProblem::EndSectionNotAfterStart { index, section: section.clone() });
            }
        }
        // An arrangement's blocks play in order, and the item ends with the last one (CORE-API 11, 2026-11-30 player
        // phase 5).
        if let Some(id) = &item.arrangement_id {
            let Some(arrangement) = found.arrangements.iter().find(|a| &a.id == id) else {
                return Err(SetlistProblem::UnknownArrangement {
                    index,
                    song_id: item.song_id.clone(),
                    arrangement: id.clone(),
                });
            };
            if item.end_section.is_some() {
                return Err(SetlistProblem::EndSectionWithArrangement { index });
            }
            // `start_section` names a section a block plays: play starts with that section's first block.
            if let Some(section) = &item.start_section {
                if !arrangement.blocks.iter().any(|b| &b.section_id == section) {
                    return Err(SetlistProblem::StartSectionOfNoBlock { index, section: section.clone() });
                }
            }
        }
        // A list that uses a value only a schema 2 file holds is written as schema 2 (CORE-API 11, 2026-11-30): the
        // caller sets `Setlist::as_saved` before this check.
        if setlist.schema == 1 && item.needs_schema_2() {
            return Err(SetlistProblem::NeedsSchema2 { index });
        }
    }
    Ok(())
}

/// `library.set_groups`: ids must be kebab and unique (`bad_message`); a group id in `in_use` (some song's stem uses
/// it) cannot be removed (`busy`); names may change.
pub fn check_groups_change(current: &Library, next: &[StemGroup], in_use: &BTreeSet<GroupId>) -> Result<(), ErrorCode> {
    let mut ids = BTreeSet::new();
    for g in next {
        if !is_kebab_id(&g.id) || !ids.insert(g.id.as_str()) {
            return Err(ErrorCode::BadMessage);
        }
    }
    let removed_in_use = current.groups.iter().any(|g| !ids.contains(g.id.as_str()) && in_use.contains(&g.id))
        || in_use.iter().any(|id| !ids.contains(id.as_str()));
    if removed_in_use {
        return Err(ErrorCode::Busy);
    }
    Ok(())
}
