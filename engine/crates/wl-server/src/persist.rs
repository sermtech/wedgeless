//! `<data>/state.json` (CORE-API section 1): written on every change, atomically (temp file in the same folder, then
//! rename), so a crash leaves the old or the new file, never half of one.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use wl_core::types::SavedState;

pub const STATE_FILE: &str = "state.json";

#[derive(Debug, thiserror::Error)]
pub enum PersistError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("state.json schema {0} is not supported")]
    Schema(u32),
}

/// `%LOCALAPPDATA%/Wedgeless` on Windows, `~/Library/Application Support/Wedgeless` on macOS.
pub fn default_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library").join("Application Support"));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")));
    base.expect("no per-user data folder (LOCALAPPDATA / HOME is not set): pass --data-dir").join("Wedgeless")
}

/// The saved state, or `None` on a first start (no file). A file that does not parse is an error, never a silent
/// fresh start.
pub fn load(data_dir: &Path) -> Result<Option<SavedState>, PersistError> {
    let text = match fs::read_to_string(data_dir.join(STATE_FILE)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let value: serde_json::Value = serde_json::from_str(&text)?;
    let schema = value.get("schema").and_then(serde_json::Value::as_u64).unwrap_or(0);
    if schema != SavedState::SCHEMA as u64 {
        return Err(PersistError::Schema(schema.min(u32::MAX as u64) as u32));
    }
    Ok(Some(serde_json::from_value(value)?))
}

/// Writes the state atomically.
pub fn save(data_dir: &Path, state: &SavedState) -> Result<(), PersistError> {
    fs::create_dir_all(data_dir)?;
    let bytes = serde_json::to_vec_pretty(state)?;
    write_atomic(&data_dir.join(STATE_FILE), &bytes)?;
    Ok(())
}

/// Writes `bytes` to a temp file next to `path`, flushes it to disk, then renames it over `path`.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().ok_or_else(|| io::Error::other(format!("{} has no folder", path.display())))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.{}.tmp", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    let written = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    let result = written.and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
