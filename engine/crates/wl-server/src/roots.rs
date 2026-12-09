//! Import roots (CORE-API 11, 2026-11-27 desk polish wave): `song.import` and `library.browse` only touch paths inside
//! the roots (the engineer's setting, then the library folder), compared in canonical form, and `library.browse`
//! lists folders and ZIP files there. Paths sent to the desk never carry Windows' `\\?\` prefix.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use wl_core::types::{BrowseEntry, BrowseKind, ErrorCode};

/// An error code and the text for the desk.
pub(crate) type Refusal = (ErrorCode, String);

/// `path` as a plain string: no `\\?\` (or `\\?\UNC\`) prefix.
pub(crate) fn plain(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    }
}

/// The setting's default: the user's Music folder, or nothing when it is not there.
pub(crate) fn default_roots() -> Vec<String> {
    let home = if cfg!(windows) { std::env::var_os("USERPROFILE") } else { std::env::var_os("HOME") };
    home.map(|h| PathBuf::from(h).join("Music")).filter(|m| m.is_dir()).map(|m| plain(&m)).into_iter().collect()
}

/// The effective roots: the setting (the default when never set), then the library folder.
pub(crate) fn effective(setting: Option<&[String]>, library: &Path) -> Vec<String> {
    let mut roots = setting.map(<[String]>::to_vec).unwrap_or_else(default_roots);
    let library = plain(library);
    if !roots.contains(&library) {
        roots.push(library);
    }
    roots
}

fn normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonical_roots(roots: &[String]) -> Vec<PathBuf> {
    roots.iter().filter_map(|r| fs::canonicalize(r).ok()).collect()
}

fn io_refusal(path: &str, e: io::Error) -> Refusal {
    (ErrorCode::BadMessage, format!("{path}: {e}"))
}

/// The canonical form of `requested` when it is inside a root. Outside every root: `not_allowed`, decided before the
/// path is read. Inside but not there: `not_found`.
pub(crate) fn resolve(roots: &[String], requested: &str) -> Result<PathBuf, Refusal> {
    let path = Path::new(requested);
    if !path.is_absolute() {
        return Err((ErrorCode::BadMessage, format!("{requested} is not an absolute path")));
    }
    let roots = canonical_roots(roots);
    let not_allowed = || (ErrorCode::NotAllowed, format!("{requested} is outside the import folders"));
    match fs::canonicalize(path) {
        Ok(found) if roots.iter().any(|r| found.starts_with(r)) => Ok(found),
        Ok(_) => Err(not_allowed()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // The nearest folder that exists, then the rest written out: inside a root is not_found, else not_allowed.
            let wanted = normalise(path);
            let mut tail = PathBuf::new();
            let mut head = wanted.as_path();
            let base = loop {
                match fs::canonicalize(head) {
                    Ok(found) => break found,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => match (head.parent(), head.file_name()) {
                        (Some(parent), Some(name)) => {
                            tail = Path::new(name).join(&tail);
                            head = parent;
                        }
                        _ => return Err(not_allowed()),
                    },
                    Err(e) => return Err(io_refusal(requested, e)),
                }
            };
            if roots.iter().any(|r| base.join(&tail).starts_with(r)) {
                Err((ErrorCode::NotFound, format!("{requested} does not exist")))
            } else {
                Err(not_allowed())
            }
        }
        Err(e) => Err(io_refusal(requested, e)),
    }
}

/// A saved song's `source.from`, read once: its canonical form, or its text when the path no longer resolves.
pub(crate) enum SavedSource {
    Canonical(PathBuf),
    /// Lower case, forward slashes, no slash at the end.
    Loose(String),
}

fn loose(s: &str) -> String {
    s.to_lowercase().replace('\\', "/").trim_end_matches('/').to_string()
}

impl SavedSource {
    pub(crate) fn of(from: &str) -> Self {
        match fs::canonicalize(from) {
            Ok(found) => SavedSource::Canonical(found),
            Err(_) => SavedSource::Loose(loose(from)),
        }
    }

    /// True when it is the folder or ZIP `canonical` (`same_source`).
    pub(crate) fn is(&self, canonical: &Path) -> bool {
        match self {
            SavedSource::Canonical(found) => found == canonical,
            SavedSource::Loose(text) => *text == loose(&plain(canonical)),
        }
    }
}

/// True when the saved song's `source.from` is the folder or ZIP `canonical`: equal in canonical form, or, when
/// the old path no longer resolves, equal as text ignoring case and slash direction.
pub(crate) fn same_source(from: &str, canonical: &Path) -> bool {
    SavedSource::of(from).is(canonical)
}

fn is_zip(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

/// The WAV and AIFF files directly in `dir`.
fn count_stems(dir: &Path) -> Result<u32, Refusal> {
    let mut n = 0;
    for item in fs::read_dir(dir).map_err(|e| io_refusal(&plain(dir), e))? {
        let item = item.map_err(|e| io_refusal(&plain(dir), e))?;
        if item.path().is_file() && wl_import::is_audio_name(&item.file_name().to_string_lossy()) {
            n += 1;
        }
    }
    Ok(n)
}

/// The saved songs, `(id, source)` each.
type Saved<'a> = [(&'a str, SavedSource)];

/// `song_id`: the first saved song whose source is `path` (the song `song.import` would update).
fn entry(name: String, path: &Path, kind: BrowseKind, saved: &Saved) -> Result<BrowseEntry, Refusal> {
    let stems = if kind == BrowseKind::Folder { count_stems(path)? } else { 0 };
    let canonical = fs::canonicalize(path).map_err(|e| io_refusal(&plain(path), e))?;
    let song_id = saved.iter().find(|(_, source)| source.is(&canonical)).map(|(id, _)| id.to_string());
    Ok(BrowseEntry { name, path: plain(path), kind, stems, song_id })
}

/// `library.browse`: `(path, parent, entries)`. Without `requested`: the roots (those that exist). `saved`: the
/// `(id, source.from)` of each saved song, in catalog order.
pub(crate) fn browse(
    roots: &[String],
    library: &Path,
    requested: Option<&str>,
    saved: &[(&str, &str)],
) -> Result<(Option<String>, Option<String>, Vec<BrowseEntry>), Refusal> {
    let read_saved = || saved.iter().map(|&(id, from)| (id, SavedSource::of(from))).collect::<Vec<_>>();
    let Some(requested) = requested else {
        let saved = read_saved();
        let mut out = Vec::new();
        for root in roots {
            let root = Path::new(root);
            if root.is_dir() {
                let name = root.file_name().map_or_else(|| plain(root), |n| n.to_string_lossy().into_owned());
                out.push(entry(name, root, BrowseKind::Folder, &saved)?);
            }
        }
        return Ok((None, None, out));
    };
    let found = resolve(roots, requested)?;
    if !found.is_dir() {
        return Err((ErrorCode::NotFound, format!("{requested} is not a folder")));
    }
    let parent = if canonical_roots(roots).contains(&found) { None } else { found.parent().map(plain) };
    let own = fs::canonicalize(library).is_ok_and(|l| l == found);
    let saved = read_saved();
    let mut out = Vec::new();
    for item in fs::read_dir(&found).map_err(|e| io_refusal(requested, e))? {
        let item = item.map_err(|e| io_refusal(requested, e))?;
        let name = item.file_name().to_string_lossy().into_owned();
        let path = item.path();
        if name.starts_with('.') || (own && ["songs", "setlists", "drafts"].contains(&name.as_str())) {
            continue;
        }
        if path.is_dir() {
            match entry(name, &path, BrowseKind::Folder, &saved) {
                Ok(e) => out.push(e),
                // A folder Windows will not open (a protected junction such as "My Music") cannot be imported: it is
                // left out, and the rest of the listing still shows.
                Err(_) if fs::read_dir(&path).is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied) => {}
                Err(e) => return Err(e),
            }
        } else if path.is_file() && is_zip(&path) {
            out.push(entry(name, &path, BrowseKind::Zip, &saved)?);
        }
    }
    out.sort_by_key(|e| e.name.to_lowercase());
    Ok((Some(plain(&found)), parent, out))
}
