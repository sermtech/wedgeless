//! The library on disk (SONG-PACKAGE section 1): `library.json`, `songs/<id>/song.json` + `stems/`,
//! `setlists/<id>.json`. Rules come from `wl_core::library`; this module only reads and writes.

use crate::persist::write_atomic;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use wl_core::library::default_library;
use wl_core::pad::KEYS;
use wl_core::timing::Timeline;
use wl_core::transport::{Catalog, CatalogSong};
use wl_core::types::{is_kebab_id, Library, PadInfo, Setlist, Song, StemGroup, Waveform};

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("{path}: {source}")]
    Json { path: PathBuf, source: serde_json::Error },
    #[error("not found: {0}")]
    NotFound(String),
    /// A saved file that breaks a contract rule (for example a song whose tempo map has no grid).
    #[error("{path}: {message}")]
    Invalid { path: PathBuf, message: String },
}

/// One library folder.
pub struct LibraryStore {
    root: PathBuf,
    /// How often each song's stems were replaced, or the song deleted, since the start: a waveform worked out from older
    /// stems is never kept. Locked while that happens and while a waveform is written.
    takes: Mutex<BTreeMap<String, u64>>,
}

/// A song or setlist file that could not be loaded: its path and why (CORE-API 11, 2026-11-30: one bad file
/// never hides the rest of the library, it is skipped and the engineers hear about it).
#[derive(Debug, Clone)]
pub struct Problem {
    pub path: String,
    pub reason: String,
}

impl LibraryError {
    /// The reason a listing skips a file, without the path (the alert names the file itself).
    fn reason(&self) -> String {
        match self {
            LibraryError::Json { source, .. } => source.to_string(),
            LibraryError::Invalid { message, .. } => message.clone(),
            other => other.to_string(),
        }
    }
}

/// Renames `file` to `<name>.bad`, replacing an older `.bad` first (a rename over an existing file fails on
/// Windows). A save over an unreadable file does this first, so nothing is lost (CORE-API 11, 2026-11-30).
fn keep_bad(file: &Path) -> Result<(), LibraryError> {
    let bad = file.with_extension("bad");
    if bad.is_file() {
        fs::remove_file(&bad)?;
    }
    fs::rename(file, &bad)?;
    Ok(())
}

/// The saved song at `file` loads: it parses and its rules hold (the same check `catalog` applies).
fn song_readable(file: &Path) -> bool {
    read_json::<Song>(file).map_or(false, |song| Timeline::new(&song).is_ok())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, LibraryError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(LibraryError::NotFound(path.display().to_string())),
        Err(e) => return Err(e.into()),
    };
    serde_json::from_str(&text).map_err(|source| LibraryError::Json { path: path.to_path_buf(), source })
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), LibraryError> {
    let bytes =
        serde_json::to_vec_pretty(value).map_err(|source| LibraryError::Json { path: path.to_path_buf(), source })?;
    write_atomic(path, &bytes)?;
    Ok(())
}

/// Copies a schema 1 setlist file to `<id>.v1`, once, before it is first written as schema 2 (CORE-API 11,
/// 2026-11-30): an existing `.v1` and a file that is not schema 1 are left alone. A copy that cannot be made (whole, it
/// is written beside and renamed) is an error: the caller must not overwrite the only one there is.
fn keep_v1(file: &Path) -> Result<(), LibraryError> {
    let kept = file.with_extension("v1");
    if kept.is_file() || !file.is_file() || !read_json::<Setlist>(file).is_ok_and(|old| old.schema == 1) {
        return Ok(());
    }
    write_atomic(&kept, &fs::read(file)?).map_err(|e| {
        LibraryError::Io(io::Error::new(e.kind(), format!("{} cannot be kept as {}: {e}", file.display(), kept.display())))
    })
}

/// Files directly inside `dir` (sorted by name), or none when it does not exist.
fn entries(dir: &Path) -> Result<Vec<PathBuf>, LibraryError> {
    let mut out = Vec::new();
    match fs::read_dir(dir) {
        Ok(rd) => {
            for entry in rd {
                out.push(entry?.path());
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    out.sort();
    Ok(out)
}

impl LibraryStore {
    /// Opens `root`, creating it and a `library.json` with the default groups (`wl_core::library::default_library`)
    /// when missing. `library.set_path` to a folder that does not exist is `not_found` (the caller checks).
    pub fn open(root: PathBuf) -> Result<Self, LibraryError> {
        fs::create_dir_all(root.join("songs"))?;
        fs::create_dir_all(root.join("setlists"))?;
        let lib = root.join("library.json");
        if !lib.exists() {
            write_json(&lib, &default_library())?;
        }
        Ok(LibraryStore { root, takes: Mutex::new(BTreeMap::new()) })
    }

    fn takes(&self) -> MutexGuard<'_, BTreeMap<String, u64>> {
        self.takes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The song's stems change, or go, while the answer is held.
    fn new_take(&self, song_id: &str) -> MutexGuard<'_, BTreeMap<String, u64>> {
        let mut takes = self.takes();
        *takes.entry(song_id.to_string()).or_default() += 1;
        takes
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The pad sounds the library offers (CORE-API 11, 2026-11-30): each `<root>/pads/<id>/` folder with the keys it
    /// has a WAV for, in `wl_core::pad::KEYS` order, ids sorted. A folder with no WAV names no sound.
    pub fn pad_sounds(&self) -> Vec<PadInfo> {
        let mut out = Vec::new();
        for dir in entries(&self.root.join("pads")).unwrap_or_default() {
            if !dir.is_dir() {
                continue;
            }
            let keys: Vec<String> =
                KEYS.iter().filter(|k| dir.join(format!("{k}.wav")).is_file()).map(|k| k.to_string()).collect();
            if !keys.is_empty() {
                out.push(PadInfo { id: dir.file_name().unwrap_or_default().to_string_lossy().into_owned(), keys });
            }
        }
        out
    }

    /// The cue packs the library offers (CORE-API 11, 2026-11-30 player phase 5): every `<root>/cues/<name>/` folder
    /// that holds at least one WAV, names sorted. The desk picks one by name.
    pub fn cue_packs(&self) -> Vec<String> {
        let mut out: Vec<String> = entries(&self.root.join("cues"))
            .unwrap_or_default()
            .into_iter()
            .filter(|dir| dir.is_dir())
            .filter(|dir| {
                entries(dir).unwrap_or_default().iter().any(|file| {
                    file.is_file() && file.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav"))
                })
            })
            .map(|dir| dir.file_name().unwrap_or_default().to_string_lossy().into_owned())
            .collect();
        out.sort();
        out
    }

    pub fn library(&self) -> Result<Library, LibraryError> {
        read_json(&self.root.join("library.json"))
    }

    /// Writes library.json (after `wl_core::library::check_groups_change`).
    pub fn set_groups(&self, groups: &[StemGroup]) -> Result<(), LibraryError> {
        write_json(&self.root.join("library.json"), &Library { schema: 1, groups: groups.to_vec() })
    }

    /// Every saved song, plus the ones skipped (a file that cannot be read: path + reason).
    pub fn songs(&self) -> Result<(Vec<Song>, Vec<Problem>), LibraryError> {
        let mut songs = Vec::new();
        let mut problems = Vec::new();
        for dir in entries(&self.root.join("songs"))? {
            let file = dir.join("song.json");
            if dir.is_dir() && file.is_file() {
                match read_json::<Song>(&file) {
                    Ok(song) => songs.push(song),
                    Err(e) => {
                        problems.push(Problem { path: file.display().to_string(), reason: e.reason() });
                    }
                }
            }
        }
        Ok((songs, problems))
    }

    /// One saved song (`song.get`).
    pub fn song(&self, song_id: &str) -> Result<Song, LibraryError> {
        if !is_kebab_id(song_id) {
            return Err(LibraryError::NotFound(song_id.to_string()));
        }
        read_json(&self.root.join("songs").join(song_id).join("song.json"))
    }

    /// Writes `songs/<id>/song.json` (after `wl_core::library::check_song`); `draft` is the import's staging folder,
    /// whose converted stems move into `songs/<id>/stems/`: renamed on the same volume (a stem that cannot be renamed
    /// fails the save and nothing is copied), copied and then removed only across volumes.
    pub fn save_song(&self, song: &Song, draft: Option<&Path>) -> Result<(), LibraryError> {
        if !is_kebab_id(&song.id) {
            return Err(LibraryError::Invalid { path: self.root.join("songs"), message: format!("bad song id {:?}", song.id) });
        }
        let dir = self.root.join("songs").join(&song.id);
        // A save over an unreadable song.json keeps the old one as `song.bad` first, so nothing is lost.
        let file = dir.join("song.json");
        if file.is_file() && !song_readable(&file) {
            keep_bad(&file)?;
        }
        let stems = dir.join("stems");
        fs::create_dir_all(&stems)?;
        let _take = draft.map(|_| self.new_take(&song.id));
        if let Some(draft) = draft {
            for file in entries(draft)? {
                let Some(name) = file.file_name() else { continue };
                if !file.is_file() {
                    continue;
                }
                let target = stems.join(name);
                match fs::rename(&file, &target) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                        fs::copy(&file, &target)?;
                        fs::remove_file(&file)?;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            // The staging folder lives under the library (wl-import): remove it and its empty parent.
            if draft.starts_with(&self.root) {
                let _ = fs::remove_dir_all(draft);
                if let Some(parent) = draft.parent() {
                    let _ = fs::remove_dir(parent);
                }
            }
            // A re-import replaces the stems: files the new song.json no longer names go, and so does the waveform
            // worked out from them (CORE-API 11).
            for file in entries(&stems)? {
                let named = file.file_name().is_some_and(|n| song.stems.iter().any(|s| n == s.file.as_str()));
                if file.is_file() && !named {
                    fs::remove_file(&file)?;
                }
            }
            let waveform = dir.join("waveform.json");
            if waveform.is_file() {
                fs::remove_file(&waveform)?;
            }
        }
        write_json(&file, song)
    }

    /// A song's waveform when an earlier save or request left `songs/<id>/waveform.json` there.
    pub fn stored_waveform(&self, song_id: &str) -> Result<Option<Waveform>, LibraryError> {
        if !is_kebab_id(song_id) {
            return Err(LibraryError::NotFound(song_id.to_string()));
        }
        let file = self.root.join("songs").join(song_id).join("waveform.json");
        if file.is_file() { read_json(&file).map(Some) } else { Ok(None) }
    }

    /// A song's waveform (`song.waveform`): the stored one, else worked out from the stems in `stems/` and stored
    /// (CORE-API 11). Stems replaced meanwhile are read again: the answer, and what is kept, is always of the stems the
    /// song has. `go_on`: see `wl_import::waveform`.
    pub fn waveform(&self, song_id: &str, go_on: &mut dyn FnMut() -> bool) -> Result<Waveform, LibraryError> {
        loop {
            let take = self.takes().get(song_id).copied();
            let song = self.song(song_id)?;
            if let Some(stored) = self.stored_waveform(song_id)? {
                return Ok(stored);
            }
            let dir = self.root.join("songs").join(song_id);
            let worked_out = wl_import::waveform(&song, &dir.join("stems"), go_on);
            let takes = self.takes();
            if takes.get(song_id).copied() != take && !matches!(worked_out, Err(wl_import::ImportError::Stopped)) {
                continue;
            }
            let waveform = worked_out
                .map_err(|e| LibraryError::Invalid { path: dir.join("stems"), message: e.to_string() })?;
            write_json(&dir.join("waveform.json"), &waveform)?;
            return Ok(waveform);
        }
    }

    /// Removes `songs/<id>/` (`song.delete`).
    pub fn delete_song(&self, song_id: &str) -> Result<(), LibraryError> {
        if !is_kebab_id(song_id) {
            return Err(LibraryError::NotFound(song_id.to_string()));
        }
        let _take = self.new_take(song_id);
        match fs::remove_dir_all(self.root.join("songs").join(song_id)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(LibraryError::NotFound(song_id.to_string())),
            Err(e) => Err(e.into()),
        }
    }

    /// Removes an import's staging folder and its empty parent (`song.delete` of a draft).
    pub fn discard_draft(&self, draft: &Path) -> Result<(), LibraryError> {
        match fs::remove_dir_all(draft) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        if let Some(parent) = draft.parent().filter(|p| p.starts_with(&self.root)) {
            let _ = fs::remove_dir(parent);
        }
        Ok(())
    }

    /// Every saved setlist, with every item's id filled (`Setlist::fill_item_ids`), plus the ones skipped (a
    /// file that cannot be read: path + reason).
    pub fn setlists(&self) -> Result<(Vec<Setlist>, Vec<Problem>), LibraryError> {
        let mut out = Vec::new();
        let mut problems = Vec::new();
        for file in entries(&self.root.join("setlists"))? {
            if file.is_file() && file.extension().is_some_and(|e| e == "json") {
                match read_json::<Setlist>(&file) {
                    Ok(mut setlist) => {
                        setlist.fill_item_ids();
                        out.push(setlist);
                    }
                    Err(e) => {
                        problems.push(Problem { path: file.display().to_string(), reason: e.reason() });
                    }
                }
            }
        }
        Ok((out, problems))
    }

    /// One saved setlist (`setlist.get`), with every item's id filled.
    pub fn setlist(&self, setlist_id: &str) -> Result<Setlist, LibraryError> {
        if !is_kebab_id(setlist_id) {
            return Err(LibraryError::NotFound(setlist_id.to_string()));
        }
        let mut setlist: Setlist = read_json(&self.root.join("setlists").join(format!("{setlist_id}.json")))?;
        setlist.fill_item_ids();
        Ok(setlist)
    }

    /// Writes `setlists/<id>.json` with every item's id filled and the schema its rows need (SONG-PACKAGE 5).
    pub fn save_setlist(&self, setlist: &Setlist) -> Result<(), LibraryError> {
        if !is_kebab_id(&setlist.id) {
            return Err(LibraryError::Invalid {
                path: self.root.join("setlists"),
                message: format!("bad setlist id {:?}", setlist.id),
            });
        }
        let filled = setlist.as_saved();
        let file = self.root.join("setlists").join(format!("{}.json", setlist.id));
        // The first time a schema 1 file becomes 2, the old one is kept as `<id>.v1` (CORE-API 11, 2026-11-30).
        if filled.schema == 2 {
            keep_v1(&file)?;
        }
        // A save over an unreadable file (the same check `setlists` applies) keeps the old one as `<id>.bad` first, so
        // nothing is lost: invalid JSON, or valid JSON that is not a readable Setlist (an unknown transition).
        if file.is_file() && read_json::<Setlist>(&file).is_err() {
            keep_bad(&file)?;
        }
        write_json(&file, &filled)
    }

    pub fn delete_setlist(&self, setlist_id: &str) -> Result<(), LibraryError> {
        if !is_kebab_id(setlist_id) {
            return Err(LibraryError::NotFound(setlist_id.to_string()));
        }
        match fs::remove_file(self.root.join("setlists").join(format!("{setlist_id}.json"))) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(LibraryError::NotFound(setlist_id.to_string())),
            Err(e) => Err(e.into()),
        }
    }

    /// Every saved song (with its `Timeline`) and setlist, plus the files skipped (path + reason), for
    /// `EngineCommand::SetCatalog`.
    pub fn catalog(&self) -> Result<(Catalog, Vec<Problem>), LibraryError> {
        let (saved, mut problems) = self.songs()?;
        let mut songs = Vec::new();
        for song in saved {
            match Timeline::new(&song) {
                Ok(timeline) => songs.push(Arc::new(CatalogSong::new(song, timeline))),
                Err(code) => problems.push(Problem {
                    path: self.root.join("songs").join(&song.id).join("song.json").display().to_string(),
                    reason: format!("tempo map refused ({code})"),
                }),
            }
        }
        let (setlists, more) = self.setlists()?;
        problems.extend(more);
        let setlists = setlists.into_iter().map(Arc::new).collect();
        Ok((Catalog { songs, setlists }, problems))
    }
}
