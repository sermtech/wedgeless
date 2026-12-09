//! Song import (SONG-PACKAGE section 1; CORE-API `song.import`).
//!
//! A folder or ZIP of WAV or AIFF stems becomes a DRAFT song: every stem converted once to 48 kHz and padded with
//! silence to the longest, the originals never changed; roles from the stem file names with track-name
//! rules (kept as data, with a 340-name test table, see [roles]); tempo and key from folder or
//! file names (`90bpm`, `_G_`, `Key of G`). A draft is not in the library and cannot be played until `song.save`.

mod render;
mod roles;
mod waveform;

pub use render::{pitch_semitones, render_copy, render_stem, scale_time, shift_key, RenderCopy, RenderError, ScaledTime};
pub use roles::role_from_name;
pub use waveform::{waveform, WAVEFORM_BINS};

use fancy_regex::Regex;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::audioadapter_buffers::owned::InterleavedOwned;
use rubato::{Fft, FixedSync, Indexing, Resampler};
use std::collections::BTreeSet;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use wl_core::library::{default_library, check_song, SongProblem};
use wl_core::types::{
    Arrangement, GroupId, Library, Song, SongMidi, SongSource, SongSourceKind, Stem, StemRole, TempoEntry, TimeSig,
    SAMPLE_RATE,
};

/// The result of an import: the draft `song.json` (`source.kind: import`), where its converted stems are staged,
/// and warnings for the desk (a role not recognised, a stem padded, a rate converted, ...).
#[derive(Clone, Debug, PartialEq)]
pub struct ImportDraft {
    pub song: Song,
    /// The staging folder (`<library>/drafts/<song_id>/stems/`, our reading) that `song.save` moves into the library.
    pub staged: PathBuf,
    /// A warning starting `needs_review:` lists stems without a role (`song.save` answers `needs_review` for them).
    pub warnings: Vec<String>,
    /// True when the draft took the id (and the settings) of the saved song it was imported from before.
    pub updates: bool,
}

/// How far a running import is (the `import` push of CORE-API 11): `stem` is the name of the stem being converted
/// (`None` before the first and after the last), `index` its 1-based number, `total` the number of stems, `percent`
/// 0..=100 of the whole import; it never falls, and it also rises while a stem is converted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub stem: Option<String>,
    pub index: usize,
    pub total: usize,
    pub percent: u8,
}

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// `song.import` answers `not_found`.
    #[error("not found: {0}")]
    NotFound(PathBuf),
    #[error("no WAV or AIFF stems in {0}")]
    NoStems(PathBuf),
    #[error("{path}: {message}")]
    Decode { path: PathBuf, message: String },
    /// The draft breaks a song.json rule other than the role-less stems (for example a group missing from library.json).
    #[error("draft song is invalid: {0}")]
    Invalid(String),
    /// `waveform`'s caller ended it.
    #[error("stopped")]
    Stopped,
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
}

/// Imports `path` (a folder or a ZIP) into a draft for the library at `library` (its root; library.json gives the
/// groups, existing song ids keep the new id unique; a library with no library.json yet uses the default groups).
/// Stems with a role get the group `group_for_role` gives and `house: true`; click and guide get `house: false` and
/// no group; a stem whose name no rule recognises gets the general role `other` (group `other`) with `house: false`
/// (never sent to the house just because its name was not recognised) and is named in a warning. The draft is checked
/// with `wl_core::library::check_song`; role-less stems (none from the import itself) come back as `needs_review:`.
pub fn import(path: &Path, library: &Path) -> Result<ImportDraft, ImportError> {
    import_with(path, library, None, &mut |_| {})
}

/// `import`, with `progress` called when the stems are counted (percent 0), when each stem starts, each time the
/// percent rises while it is converted (decoding, rate conversion, writing), when it is written, and when the padding
/// is done; and with `update` = the saved song this folder was imported from before:
/// the draft then takes its id, title, artist, key, tempo map, first downbeat, MIDI program, the sections that still
/// fit the new length, and for each stem of the same name its role, group, level, pan and house flag.
pub fn import_with(
    path: &Path,
    library: &Path,
    update: Option<&Song>,
    progress: &mut dyn FnMut(Progress),
) -> Result<ImportDraft, ImportError> {
    if !path.exists() {
        return Err(ImportError::NotFound(path.to_path_buf()));
    }
    let is_zip = path.is_file();
    let base = if is_zip { path.file_stem() } else { path.file_name() }
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut entries = if is_zip { zip_entries(path)? } else { folder_entries(path)? };
    if entries.is_empty() {
        return Err(ImportError::NoStems(path.to_path_buf()));
    }
    entries.sort_by_key(|e| (e.name.to_lowercase(), e.sort_key.clone()));

    let lib = read_library(library)?;
    let title = title_from(&base);
    let id = match update {
        Some(old) => old.id.clone(),
        // A draft keeps its id (and its folder) until it is saved or discarded (CORE-API 11, 2026-12-01).
        None => unique_song_id(&[&library.join("songs"), &library.join("drafts")], &kebab(&title, "song")),
    };
    let stems_dir = library.join("drafts").join(&id).join("stems");
    if stems_dir.exists() {
        fs::remove_dir_all(&stems_dir)?;
    }
    fs::create_dir_all(&stems_dir)?;
    let mut staging = Staging { stems: stems_dir.clone(), done: false };

    let mut warnings = Vec::new();
    let mut stems = Vec::new();
    let mut lengths = Vec::new();
    let mut zip = if is_zip { Some(zip::ZipArchive::new(fs::File::open(path)?).map_err(|e| decode_err(path, e))?) } else { None };
    let mut used_files = BTreeSet::new();
    let mut used_ids = BTreeSet::new();
    let total = entries.len();
    // The stems take 0..90 %, the padding and the checks the rest.
    let at = |done: usize| (done * 90 / total) as u8;
    progress(Progress { stem: None, index: 0, total, percent: 0 });
    let mut unrecognised: Vec<String> = Vec::new();
    for (n, e) in entries.iter().enumerate() {
        progress(Progress { stem: Some(e.name.clone()), index: n + 1, total, percent: at(n) });
        // Inside the stem's share: decoding takes it to 30 %, a rate conversion (when there is one) to 70 %, writing
        // the rest; a call only when the whole-import percent rises, never at the share's end (the call after the
        // stem makes that).
        let mut sent = at(n);
        let mut step = |done: f64| {
            let p = at(n) + ((at(n + 1) - at(n)) as f64 * done.clamp(0.0, 1.0)) as u8;
            if p > sent && p < at(n + 1) {
                sent = p;
                progress(Progress { stem: Some(e.name.clone()), index: n + 1, total, percent: p });
            }
        };
        let bytes = match (&mut zip, &e.origin) {
            (Some(z), Origin::Zip(i)) => {
                let f = z.by_index(*i).map_err(|err| decode_err(path, err))?;
                // The size in the ZIP's directory may be wrong: no more than the limit is ever unpacked.
                let mut b = Vec::new();
                f.take(MAX_ENTRY + 1).read_to_end(&mut b)?;
                if b.len() as u64 > MAX_ENTRY {
                    return Err(too_big(&e.name));
                }
                b
            }
            (_, Origin::File(p)) => fs::read(p)?,
            (None, Origin::Zip(_)) => unreachable!("zip entry without an archive"),
        };
        let label = PathBuf::from(&e.name);
        let clip = decode(bytes, &e.ext, &mut |f| step(0.3 * f))
            .and_then(finite)
            .map_err(|m| ImportError::Decode { path: label.clone(), message: m })?;
        if clip.missing > 0 {
            warnings.push(format!(
                "stem {}: the file is cut off: {:.1} s missing ({} samples at {} Hz), filled with silence",
                e.name,
                clip.missing as f64 / clip.rate as f64,
                clip.missing,
                clip.rate
            ));
        }
        let frames = clip.samples.len() / clip.channels;
        let (samples, written_from) = if clip.rate == SAMPLE_RATE {
            (clip.samples, 0.3)
        } else {
            warnings.push(format!("stem {}: converted from {} Hz to 48000 Hz", e.name, clip.rate));
            let out = resample(&clip.samples, clip.channels, clip.rate, frames, &mut |f| step(0.3 + 0.4 * f))
                .map_err(|m| ImportError::Decode { path: label.clone(), message: m })?;
            (out, 0.7)
        };
        let frames = samples.len() / clip.channels;
        let stem_id = unique(&mut used_ids, kebab(&e.name, "stem"));
        let file = format!("{}.wav", unique_lower(&mut used_files, file_safe(&e.name)));
        write_wav(&stems_dir.join(&file), clip.channels, &samples, &mut |f| step(written_from + (1.0 - written_from) * f))?;
        // A name no rule knows gets the general role Other, never the house (SONG-PACKAGE 1, CORE-API 11).
        let named = role_from_name(&e.name).or_else(|| roles::wedgeless_role(&e.name));
        if named.is_none() {
            unrecognised.push(e.name.clone());
        }
        let role = Some(named.unwrap_or(StemRole::Other));
        let routed = named.is_some_and(|r| !matches!(r, StemRole::Click | StemRole::Guide));
        stems.push(Stem {
            id: stem_id,
            file,
            name: e.name.clone(),
            channels: clip.channels as u8,
            role,
            group: role.and_then(group_for_role),
            default_db: 0.0,
            pan: 0.0,
            house: routed,
            mute: false,
        });
        lengths.push(frames);
        progress(Progress { stem: Some(e.name.clone()), index: n + 1, total, percent: at(n + 1) });
    }
    let longest = lengths.iter().copied().max().unwrap_or(0);
    for (stem, &frames) in stems.iter().zip(&lengths) {
        if frames < longest {
            pad_wav(&stems_dir.join(&stem.file), stem.channels as usize, (longest - frames) as usize)?;
            warnings.push(format!("stem {}: padded with {} samples of silence", stem.name, longest - frames));
        }
    }

    progress(Progress { stem: None, index: total, total, percent: 99 });

    let names: Vec<&str> = std::iter::once(base.as_str()).chain(entries.iter().map(|e| e.name.as_str())).collect();
    let (bpm, key) = tempo_and_key(&names);
    let bpm = match bpm {
        Some(b) => b,
        None => {
            warnings.push("tempo not found in the names: set to 120 bpm, edit it".to_string());
            120.0
        }
    };
    let mut song = Song {
        schema: 1,
        id: id.clone(),
        title,
        artist: String::new(),
        key,
        sample_rate: SAMPLE_RATE,
        length_samples: longest as u64,
        first_downbeat_sample: 0,
        tempo_map: vec![TempoEntry { at_sample: 0, bpm, ts: TimeSig(4, 4) }],
        stems,
        sections: Vec::new(),
        midi: SongMidi { program: None },
        source: SongSource { kind: SongSourceKind::Import, from: path.to_string_lossy().into_owned(), imported_at: today() },
        arrangements: Vec::new(),
    };
    if let Some(old) = update {
        carry_over(&mut song, old);
    }
    if !unrecognised.is_empty() {
        warnings.push(format!(
            "not recognised, set to Other and kept out of the house (check them): {}",
            unrecognised.join(", ")
        ));
    }
    match check_song(&song, &lib) {
        Ok(_) => {}
        Err(SongProblem::NeedsReview { stems }) => {
            warnings.push(format!("needs_review: stems without a role: {}", stems.join(", ")));
        }
        Err(other) => return Err(ImportError::Invalid(other.to_string())),
    }
    staging.done = true;
    Ok(ImportDraft { song, staged: stems_dir, warnings, updates: update.is_some() })
}

/// The staging folder of an import that runs: one that fails leaves nothing behind, so its id is free again.
struct Staging {
    stems: PathBuf,
    done: bool,
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.done {
            let _ = fs::remove_dir_all(&self.stems);
            if let Some(parent) = self.stems.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
}

/// A re-import keeps what the engineer set on the saved song `old`: the stems are matched by name.
fn carry_over(song: &mut Song, old: &Song) {
    song.title = old.title.clone();
    song.artist = old.artist.clone();
    song.key = old.key.clone();
    song.tempo_map = old.tempo_map.clone();
    song.first_downbeat_sample = old.first_downbeat_sample;
    song.midi = old.midi.clone();
    song.sections = old.sections.iter().filter(|s| s.end_sample <= song.length_samples).cloned().collect();
    // A re-import keeps the arrangements: a block names a section, a bar and a beat, never a sample
    // (CORE-API 11, 2026-11-30 player phase 5).
    let sections: BTreeSet<&str> = song.sections.iter().map(|s| s.id.as_str()).collect();
    song.arrangements = old
        .arrangements
        .iter()
        .map(|a| {
            let blocks = a.blocks.iter().filter(|b| sections.contains(b.section_id.as_str())).cloned().collect();
            Arrangement { blocks, ..a.clone() }
        })
        .filter(|a| !a.blocks.is_empty())
        .collect();
    for stem in &mut song.stems {
        if let Some(prev) = old.stems.iter().find(|p| p.name == stem.name) {
            stem.role = prev.role;
            stem.group = prev.group.clone();
            stem.default_db = prev.default_db;
            stem.pan = prev.pan;
            stem.house = prev.house;
            stem.mute = prev.mute;
        }
    }
}

/// True for a file name the import reads as a stem (WAV or AIFF).
pub fn is_audio_name(file_name: &str) -> bool {
    audio_ext(file_name).is_some()
}

/// The default library group of a role (SONG-PACKAGE 2): drums -> drums, percussion -> percussion, bass -> bass,
/// keys and synth -> keys, guitar -> guitars, vocals -> bgv, pad and fx -> pads, other -> other; click and guide ->
/// none (our reading of the default group list).
pub fn group_for_role(role: StemRole) -> Option<GroupId> {
    let g = match role {
        StemRole::Click | StemRole::Guide => return None,
        StemRole::Drums => "drums",
        StemRole::Percussion => "percussion",
        StemRole::Bass => "bass",
        StemRole::Keys | StemRole::Synth => "keys",
        StemRole::Guitar => "guitars",
        StemRole::Vocals => "bgv",
        StemRole::Pad | StemRole::Fx => "pads",
        StemRole::Other => "other",
    };
    Some(g.to_string())
}

// ---- reading the input ----

enum Origin {
    File(PathBuf),
    Zip(usize),
}

struct Entry {
    /// File name without its extension.
    name: String,
    ext: String,
    sort_key: String,
    origin: Origin,
}

fn audio_ext(file_name: &str) -> Option<(String, String)> {
    let (stem, ext) = file_name.rsplit_once('.')?;
    let ext = ext.to_lowercase();
    matches!(ext.as_str(), "wav" | "wave" | "aif" | "aiff" | "aifc").then(|| (stem.to_string(), ext))
}

fn ignored(components: &[&str]) -> bool {
    components.iter().any(|c| c.starts_with("__MACOSX") || c.starts_with('.'))
}

fn folder_entries(dir: &Path) -> Result<Vec<Entry>, ImportError> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<Entry>) -> Result<(), ImportError> {
        for item in fs::read_dir(dir)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            if ignored(&[&name]) {
                continue;
            }
            let rel_path = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if item.file_type()?.is_dir() {
                walk(&item.path(), &rel_path, out)?;
            } else if let Some((stem, ext)) = audio_ext(&name) {
                out.push(Entry { name: stem, ext, sort_key: rel_path, origin: Origin::File(item.path()) });
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out)?;
    Ok(out)
}

/// The most a stem in a ZIP may unpack to (CORE-API 11, 2026-12-01): 1 GiB, about 45 minutes of 32-bit stereo.
const MAX_ENTRY: u64 = 1 << 30;

fn too_big(stem: &str) -> ImportError {
    ImportError::Decode { path: PathBuf::from(stem), message: "unpacks to more than 1 GiB".to_string() }
}

fn zip_entries(path: &Path) -> Result<Vec<Entry>, ImportError> {
    let mut archive = zip::ZipArchive::new(fs::File::open(path)?).map_err(|e| decode_err(path, e))?;
    let mut out = Vec::new();
    for i in 0..archive.len() {
        let f = archive.by_index(i).map_err(|e| decode_err(path, e))?;
        if !f.is_file() {
            continue;
        }
        let full = f.name().map_err(|e| decode_err(path, e))?.replace('\\', "/");
        let parts: Vec<&str> = full.split('/').collect();
        if ignored(&parts) {
            continue;
        }
        if let Some((stem, ext)) = audio_ext(parts[parts.len() - 1]) {
            if f.size() > MAX_ENTRY {
                return Err(too_big(&stem));
            }
            out.push(Entry { name: stem, ext, sort_key: full.clone(), origin: Origin::Zip(i) });
        }
    }
    Ok(out)
}

fn decode_err(path: &Path, e: impl std::fmt::Display) -> ImportError {
    ImportError::Decode { path: path.to_path_buf(), message: e.to_string() }
}

fn read_library(library: &Path) -> Result<Library, ImportError> {
    let file = library.join("library.json");
    if !file.exists() {
        return Ok(default_library());
    }
    let text = fs::read_to_string(&file)?;
    serde_json::from_str(&text).map_err(|e| decode_err(&file, e))
}

// ---- audio ----

struct Clip {
    rate: u32,
    channels: usize,
    /// Interleaved.
    samples: Vec<f32>,
    /// Frames the header gives that a cut-off file does not have (at `rate`); 0 for a whole file.
    missing: u64,
}

/// A WAV or AIFF file cut off before the end its header gives (an interrupted copy or download): its audio data chunk
/// says more bytes than the file holds. That chunk, and the outer RIFF or FORM chunk, are made to end where the file
/// ends, so the audio that is there decodes; the result is the number of frames the header gave. `None`, with
/// `bytes` unchanged, for a whole file and for a layout not read here (it then decodes, or fails, as it is).
fn mend_cut_off(bytes: &mut [u8]) -> Option<u64> {
    let len = bytes.len();
    let big_endian = match (bytes.get(0..4)?, bytes.get(8..12)?) {
        (b"RIFF", b"WAVE") => false,
        (b"FORM", b"AIFF" | b"AIFC") => true,
        _ => return None,
    };
    let field = |b: &[u8], at: usize| {
        let q = [b[at], b[at + 1], b[at + 2], b[at + 3]];
        if big_endian { u32::from_be_bytes(q) } else { u32::from_le_bytes(q) }
    };
    let put = |v: usize| if big_endian { (v as u32).to_be_bytes() } else { (v as u32).to_le_bytes() };
    let data_id: &[u8] = if big_endian { b"SSND" } else { b"data" };
    let mut frame_bytes = None;
    let mut at = 12;
    while at + 8 <= len {
        let size = field(bytes, at + 4) as usize;
        let body = at + 8;
        let id = &bytes[at..at + 4];
        if id == data_id {
            if body + size <= len {
                return None;
            }
            // WAVE audio starts at the chunk body; AIFF audio after its offset and block size fields and the offset.
            let audio = if big_endian { body + 8 + field(bytes, body) as usize } else { body };
            let frame = frame_bytes.filter(|&f| f > 0)?;
            if audio > len || audio - body > size {
                return None;
            }
            let promised = ((size - (audio - body)) / frame) as u64;
            bytes[at + 4..at + 8].copy_from_slice(&put(len - body));
            bytes[4..8].copy_from_slice(&put(len - 8));
            return Some(promised);
        }
        if !big_endian && id == b"fmt " && body + 14 <= len {
            // WAVE fmt: the block align (bytes per frame) at 12.
            frame_bytes = Some(u16::from_le_bytes([bytes[body + 12], bytes[body + 13]]) as usize);
        } else if big_endian && id == b"COMM" && body + 8 <= len {
            // AIFF COMM: the channels at 0, the bits per sample at 6.
            let channels = u16::from_be_bytes([bytes[body], bytes[body + 1]]) as usize;
            let bits = u16::from_be_bytes([bytes[body + 6], bytes[body + 7]]) as usize;
            frame_bytes = Some(channels * bits.div_ceil(8));
        }
        at = body + size + size % 2;
    }
    None
}

/// Decodes a whole stem; `tick` gets the share of `bytes` read so far (0..=1) after each packet. A cut-off WAV or AIFF
/// (`mend_cut_off`) gives the audio that is there and the frames missing.
fn decode(mut bytes: Vec<u8>, ext: &str, tick: &mut dyn FnMut(f64)) -> Result<Clip, String> {
    let promised = mend_cut_off(&mut bytes);
    let total = bytes.len().max(1);
    let mss = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(ext);
    let mut format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| e.to_string())?;
    let track = format.default_track(TrackType::Audio).ok_or("no audio track")?;
    let track_id = track.id;
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or("not an audio track")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| e.to_string())?;
    let mut spec = None;
    let mut samples: Vec<f32> = Vec::new();
    let mut chunk: Vec<f32> = Vec::new();
    let mut read = 0usize;
    while let Some(packet) = format.next_packet().map_err(|e| e.to_string())? {
        read += packet.data.len();
        tick(read as f64 / total as f64);
        if packet.track_id != track_id {
            continue;
        }
        let buf = decoder.decode(&packet).map_err(|e| e.to_string())?;
        spec.get_or_insert_with(|| (buf.spec().rate(), buf.spec().channels().count()));
        chunk.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut chunk);
        samples.extend_from_slice(&chunk);
    }
    let (rate, channels) = spec.ok_or("no audio frames")?;
    if channels != 1 && channels != 2 {
        return Err(format!("{channels} channels: a stem must be mono or stereo"));
    }
    let missing = promised.map_or(0, |p| p.saturating_sub((samples.len() / channels) as u64));
    Ok(Clip { rate, channels, samples, missing })
}

/// The clip, or why it is refused: a sample that is not a number or infinite would reach every mix and the house
/// (CORE-API 11, 2026-12-01).
fn finite(clip: Clip) -> Result<Clip, String> {
    match clip.samples.iter().position(|x| !x.is_finite()) {
        None => Ok(clip),
        Some(at) => {
            let frame = at / clip.channels;
            Err(format!("a sample is not a finite number (frame {frame}, {:.1} s)", frame as f64 / clip.rate as f64))
        }
    }
}

/// FFT resampling of a whole stem to 48 kHz in one pass, chunk by chunk (`tick` gets the share of the input done);
/// the result has exactly round(frames * 48000 / rate) frames.
fn resample(samples: &[f32], channels: usize, rate: u32, frames: usize, tick: &mut dyn FnMut(f64)) -> Result<Vec<f32>, String> {
    let target = (frames as u64 * SAMPLE_RATE as u64 + rate as u64 / 2) / rate as u64;
    let target = target as usize;
    if frames == 0 {
        return Ok(vec![0.0; target * channels]);
    }
    // Past this the transform's sums are not finite any more (and the converter panics).
    if samples.iter().any(|x| x.abs() > 1e30) {
        return Err("a sample is too large to convert: it is not audio".to_string());
    }
    let mut r = Fft::<f32>::new(rate as usize, SAMPLE_RATE as usize, 1024, channels, FixedSync::Both)
        .map_err(|e| e.to_string())?;
    let input = InterleavedSlice::new(samples, channels, frames).map_err(|e| e.to_string())?;
    // The loop of `Resampler::process_all`, with a tick per chunk: whole chunks, the last partial one, then zeros until
    // the filter's delay (the first `output_delay` frames out) and `target` frames are out.
    let delay = r.output_delay();
    let mut out = InterleavedOwned::<f32>::new(0.0, channels, r.process_all_needed_output_len(frames));
    let mut at = Indexing { input_offset: 0, output_offset: 0, active_channels_mask: None, partial_len: None };
    while frames - at.input_offset > r.input_frames_next() {
        let (read, wrote) = r.process_into_buffer(&input, &mut out, Some(&at)).map_err(|e| e.to_string())?;
        at.input_offset += read;
        at.output_offset += wrote;
        tick(at.input_offset as f64 / frames as f64);
    }
    let left = frames - at.input_offset;
    if left > 0 {
        at.partial_len = Some(left);
        let (_, wrote) = r.process_into_buffer(&input, &mut out, Some(&at)).map_err(|e| e.to_string())?;
        at.output_offset += wrote;
    }
    at.partial_len = Some(0);
    while at.output_offset < delay + target {
        let (_, wrote) = r.process_into_buffer(&input, &mut out, Some(&at)).map_err(|e| e.to_string())?;
        at.output_offset += wrote;
    }
    let mut data = out.take_data();
    data.truncate((delay + target) * channels);
    data.drain(..delay * channels);
    Ok(data)
}

fn wav_spec(channels: usize) -> hound::WavSpec {
    hound::WavSpec {
        channels: channels as u16,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    }
}

/// Writes a stem; `tick` gets the share written so far (0..=1), about 100 times.
fn write_wav(path: &Path, channels: usize, samples: &[f32], tick: &mut dyn FnMut(f64)) -> Result<(), ImportError> {
    let mut w = hound::WavWriter::create(path, wav_spec(channels)).map_err(|e| decode_err(path, e))?;
    let chunk = (samples.len() / 100).max(1);
    for (k, part) in samples.chunks(chunk).enumerate() {
        tick((k * chunk) as f64 / samples.len() as f64);
        for s in part {
            w.write_sample(*s).map_err(|e| decode_err(path, e))?;
        }
    }
    w.finalize().map_err(|e| decode_err(path, e))
}

fn pad_wav(path: &Path, channels: usize, frames: usize) -> Result<(), ImportError> {
    let mut w = hound::WavWriter::append(path).map_err(|e| decode_err(path, e))?;
    for _ in 0..frames * channels {
        w.write_sample(0.0f32).map_err(|e| decode_err(path, e))?;
    }
    w.finalize().map_err(|e| decode_err(path, e))
}

// ---- names ----

static BPM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(\d{2,3}(?:\.\d+)?)\s*bpm").expect("bpm"));
static KEY_OF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bkey of ([a-g])([#b]?)(m(?:in(?:or)?)?(?![a-z]))?(?![a-z0-9])").expect("key of"));
static KEY_UNDERSCORE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|_)([A-G])([#b]?)(m?)(?:_|$)").expect("key underscore"));

fn grp<'a>(c: &fancy_regex::Captures<'a, &'a str>, i: usize) -> &'a str {
    c.get(i).map_or("", |m| m.as_str())
}

/// Tempo and key from the names in order (folder name first); the first name that has one wins.
fn tempo_and_key(names: &[&str]) -> (Option<f64>, Option<String>) {
    let mut bpm = None;
    let mut key = None;
    for n in names {
        if bpm.is_none() {
            if let Some(c) = BPM.captures(n).expect("bpm match") {
                let v: f64 = grp(&c, 1).parse().expect("bpm number");
                if (20.0..=300.0).contains(&v) {
                    bpm = Some(v);
                }
            }
        }
        if key.is_none() {
            if let Some(c) = KEY_OF.captures(n).expect("key match") {
                let minor = c.get(3).is_some();
                key = Some(format!("{}{}{}", grp(&c, 1).to_uppercase(), grp(&c, 2), if minor { "m" } else { "" }));
            } else if let Some(c) = KEY_UNDERSCORE.captures(n).expect("key match") {
                key = Some(format!("{}{}{}", grp(&c, 1), grp(&c, 2), grp(&c, 3)));
            }
        }
    }
    (bpm, key)
}

/// The folder or ZIP name without the tempo and key words; underscores read as spaces.
fn title_from(base: &str) -> String {
    let s = BPM.replace_all(base, " ");
    let s = KEY_OF.replace_all(&s, " ");
    let s = KEY_UNDERSCORE.replace_all(&s, " ");
    let s = s.replace('_', " ");
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = s.trim_matches(|c: char| c == '-' || c == '.' || c.is_whitespace()).to_string();
    if s.is_empty() { base.to_string() } else { s }
}

/// Lowercase kebab ASCII (SONG-PACKAGE section 1); `fallback` when no ASCII letter or digit is left.
pub(crate) fn kebab(s: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            if gap && !out.is_empty() {
                out.push('-');
            }
            gap = false;
            out.push(c.to_ascii_lowercase());
        } else {
            gap = true;
        }
    }
    if out.is_empty() { fallback.to_string() } else { out }
}

fn file_safe(name: &str) -> String {
    let s: String = name.chars().map(|c| if r#"<>:"/\|?*"#.contains(c) || c.is_control() { '_' } else { c }).collect();
    let s = s.trim().trim_end_matches('.').to_string();
    if s.is_empty() { "stem".to_string() } else { s }
}

fn unique(used: &mut BTreeSet<String>, base: String) -> String {
    let mut n = 1;
    let mut cand = base.clone();
    while !used.insert(cand.clone()) {
        n += 1;
        cand = format!("{base}-{n}");
    }
    cand
}

/// Like `unique` but case-insensitive (Windows file names).
fn unique_lower(used: &mut BTreeSet<String>, base: String) -> String {
    let mut n = 1;
    let mut cand = base.clone();
    while !used.insert(cand.to_lowercase()) {
        n += 1;
        cand = format!("{base}-{n}");
    }
    cand
}

pub(crate) fn unique_song_id(dirs: &[&Path], base: &str) -> String {
    let mut n = 1;
    let mut cand = base.to_string();
    while dirs.iter().any(|d| d.join(&cand).exists()) {
        n += 1;
        cand = format!("{base}-{n}");
    }
    cand
}

/// Today (UTC) as an ISO date.
pub(crate) fn today() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_secs();
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}
