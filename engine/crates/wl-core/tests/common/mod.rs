//! Shared helpers for the wl-core behaviour tests: contract fixtures and small songs, setlists and catalogs.
#![allow(dead_code)]

use serde::de::DeserializeOwned;
use std::path::PathBuf;
use std::sync::Arc;
use wl_core::timing::Timeline;
use wl_core::transport::{Catalog, CatalogSong};
use wl_core::types::*;

pub fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../docs/contracts/fixtures").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

pub fn doc<T: DeserializeOwned>(name: &str) -> T {
    serde_json::from_str(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// A song with one tempo segment per `tempo` entry and the given sections (id, kind, start, end).
pub fn song(
    id: &str,
    first_downbeat: u64,
    tempo: &[(u64, f64, u32, u32)],
    length: u64,
    sections: &[(&str, SectionKind, u64, u64)],
) -> Song {
    let mut s: Song = doc("song-valid.json");
    s.id = id.to_string();
    s.first_downbeat_sample = first_downbeat;
    s.length_samples = length;
    s.tempo_map = tempo.iter().map(|&(at, bpm, n, d)| TempoEntry { at_sample: at, bpm, ts: TimeSig(n, d) }).collect();
    s.sections = sections
        .iter()
        .map(|&(id, kind, start, end)| Section {
            id: id.to_string(),
            kind,
            label: id.to_string(),
            start_sample: start,
            end_sample: end,
        })
        .collect();
    s
}

/// 120 bpm 4/4 from sample 0 (beat 24000, bar 96000), 40 bars. "tag" ends off the grid at 1200100, where "bridge"
/// starts.
pub fn grid_song(id: &str) -> Song {
    use SectionKind::*;
    song(
        id,
        0,
        &[(0, 120.0, 4, 4)],
        3_840_000,
        &[
            ("intro", Intro, 0, 384_000),
            ("verse", Verse, 384_000, 768_000),
            ("chorus", Chorus, 768_000, 1_152_000),
            ("tag", Tag, 1_152_000, 1_200_100),
            ("bridge", Bridge, 1_200_100, 1_536_000),
            ("outro", Outro, 1_536_000, 3_840_000),
        ],
    )
}

pub fn catalog_song(song: Song) -> Arc<CatalogSong> {
    let timeline = Timeline::new(&song).unwrap_or_else(|e| panic!("{}: {e}", song.id));
    Arc::new(CatalogSong::new(song, timeline))
}

pub fn catalog(songs: Vec<Song>, setlists: Vec<Setlist>) -> Arc<Catalog> {
    Arc::new(Catalog {
        songs: songs.into_iter().map(catalog_song).collect(),
        setlists: setlists.into_iter().map(Arc::new).collect(),
    })
}

pub fn item(song_id: &str, count_in_bars: u8, start_section: Option<&str>, transition: Transition) -> SetlistItem {
    SetlistItem {
        id: String::new(),
        song_id: song_id.to_string(),
        count_in_bars,
        start_section: start_section.map(str::to_string),
        transition,
        transition_ms: None,
        end_section: None,
        arrangement_id: None,
        notes: String::new(),
    }
}

/// A setlist whose items have ids `i1`, `i2`, ... by position.
pub fn setlist(id: &str, items: Vec<SetlistItem>) -> Setlist {
    let mut setlist = Setlist { schema: 1, id: id.to_string(), name: id.to_string(), items };
    setlist.fill_item_ids();
    setlist
}
