//! The offline render of a copy of a saved song in another key or tempo (CORE-API 11, 2026-11-30 phase 6): every
//! stem stretched file by file into a draft folder (never the audio thread), the percussion, drums and click stems
//! without the pitch shift, and the song's time data (tempo map on bar lines, sections, first downbeat, length) and
//! key scaled onto the new grid. The caller saves the draft into the library and reports the progress; the original
//! song is never touched.

use crate::{kebab, today, Progress};
use signalsmith_stretch::Stretch;
use std::fs;
use std::path::{Path, PathBuf};
use wl_core::pad::{key_at, root};
use wl_core::types::{Section, Song, SongSource, SongSourceKind, StemRole, TempoEntry, SAMPLE_RATE};

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("{path}: {message}")]
    Stem { path: PathBuf, message: String },
    /// `Stretch::exact` needs a song long enough for the stretcher's own latency (about a tenth of a second at
    /// 48 kHz); a real song always is.
    #[error("the song is {frames} frames long: too short to render at {tempo_pct}% (the stretcher needs at least {need})")]
    TooShort { frames: usize, tempo_pct: f64, need: usize },
    /// The job was cancelled: nothing more is rendered; the caller removes the draft folder.
    #[error("cancelled")]
    Cancelled,
}

/// The result of a render: the draft copy (`source.kind: import`, `source.from` = the original's id) and where its
/// rendered stems are staged, plus warnings for the desk (a stem peaking above 1.0, kept as float).
pub struct RenderCopy {
    pub song: Song,
    /// The staging folder (`<library>/drafts/<new_id>/stems/`) that `song.save` moves into the library.
    pub staged: PathBuf,
    pub warnings: Vec<String>,
}

/// The pitch shift of one stem: percussion, drums and click are stretched but never pitch shifted (CORE-API 11,
/// 2026-11-30 phase 6); every other stem, a role-less one included, moves with the song.
pub fn pitch_semitones(role: Option<StemRole>, semitones: f32) -> f32 {
    match role {
        Some(StemRole::Click | StemRole::Drums | StemRole::Percussion) => 0.0,
        _ => semitones,
    }
}

/// The key moved by whole `semitones` (`Db`, `Eb` style names; a minor keeps its m). A fraction of a semitone has
/// no note name and a key the import never made (not `<letter A-G><# or b>[m]`) has none either: both stay as they
/// are (the key is display only, SONG-PACKAGE 3).
pub fn shift_key(key: Option<&str>, semitones: f32) -> Option<String> {
    let key = key?;
    if semitones.fract() != 0.0 {
        return Some(key.to_string());
    }
    if key.is_empty() {
        return None;
    }
    let Some((pitch, rest)) = root(key) else { return Some(key.to_string()) };
    let minor = if rest == "m" { "m" } else { "" };
    Some(format!("{}{minor}", key_at(pitch + semitones as i32)))
}

/// The song's time data scaled to `tempo_pct` (`scale_time`).
pub struct ScaledTime {
    pub first_downbeat: u64,
    pub length_samples: u64,
    pub tempo_map: Vec<TempoEntry>,
    pub sections: Vec<Section>,
}

/// Scales the song's time data to `tempo_pct` (the new tempo as a percent of the old; 95 = a little slower): the
/// first downbeat, the sections and the length at `round(position * 100 / tempo_pct)`, and every tempo map entry
/// after the first re-snapped ON a bar line of the segment before it (SONG-PACKAGE 3) -- the scaled position alone
/// can sit a rounding away from the line.
pub fn scale_time(song: &Song, tempo_pct: f64) -> ScaledTime {
    let f = 100.0 / tempo_pct;
    let at = |p: u64| (p as f64 * f).round() as u64;
    let mut tempo_map: Vec<TempoEntry> = Vec::with_capacity(song.tempo_map.len());
    for (i, e) in song.tempo_map.iter().enumerate() {
        let bpm = e.bpm * tempo_pct / 100.0;
        if i == 0 {
            tempo_map.push(TempoEntry { at_sample: at(song.first_downbeat_sample), bpm, ts: e.ts });
        } else {
            // Snap onto the new grid's bar lines of the segment before: line n is round(a + n * L), always from
            // the segment's start (SONG-PACKAGE 4), never less than one bar after it (the map stays sorted).
            let prev = &tempo_map[i - 1];
            let beat = SAMPLE_RATE as f64 * 60.0 / prev.bpm;
            let bar = beat * prev.ts.num() as f64;
            let n = ((at(e.at_sample) - prev.at_sample) as f64 / bar).round().max(1.0) as i64;
            let at_sample = (prev.at_sample as f64 + n as f64 * bar).round() as u64;
            tempo_map.push(TempoEntry { at_sample, bpm, ts: e.ts });
        }
    }
    ScaledTime {
        first_downbeat: at(song.first_downbeat_sample),
        length_samples: at(song.length_samples),
        sections: song
            .sections
            .iter()
            .map(|s| Section { start_sample: at(s.start_sample), end_sample: at(s.end_sample), ..s.clone() })
            .collect(),
        tempo_map,
    }
}

/// The output length of a stretch: `round(len * 100 / tempo_pct)` frames (the contract's exact length, the same for
/// every stem of a song so they stay aligned).
fn stretched_len(frames: usize, tempo_pct: f64) -> u64 {
    (frames as f64 * 100.0 / tempo_pct).round() as u64
}

/// Renders one stem WAV (48 kHz, mono or stereo, float or int) to a float WAV at `tempo_pct` and `semitones`, exact
/// output length `round(len * 100 / tempo_pct)`; `Stretch::exact` compensates the stretcher's input and output
/// latency itself (the impulse-train test proves the alignment). Returns the output's peak: the file is float, so a
/// peak above 1.0 is kept, never clipped.
pub fn render_stem(input: &Path, output: &Path, tempo_pct: f64, semitones: f32) -> Result<f32, RenderError> {
    let mut reader = hound::WavReader::open(input).map_err(stem_error(input))?;
    let spec = reader.spec();
    if spec.sample_rate != SAMPLE_RATE {
        return Err(stem_error(input)(format!("{} Hz: a stem is 48000 Hz", spec.sample_rate)));
    }
    let channels = spec.channels as usize;
    let samples: Result<Vec<f32>, hound::Error> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect(),
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader.samples::<i32>().map(|s| s.map(|s| s as f32 * scale)).collect()
        }
    };
    let samples = samples.map_err(stem_error(input))?;
    let frames = samples.len() / channels;
    let out_frames = stretched_len(frames, tempo_pct) as usize;

    let mut stretch = Stretch::preset_default(channels as u32, SAMPLE_RATE);
    stretch.set_transpose_factor_semitones(semitones, None);
    let mut out = vec![0.0f32; out_frames * channels];
    if !stretch.exact(&samples, &mut out) {
        return Err(RenderError::TooShort { frames, tempo_pct, need: stretch.output_latency() * 2 });
    }
    let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    write_float_wav(output, channels, &out)?;
    Ok(peak)
}

/// An error of one stem file.
fn stem_error<E: ToString>(path: &Path) -> impl Fn(E) -> RenderError + '_ {
    move |e| RenderError::Stem { path: path.to_path_buf(), message: e.to_string() }
}

/// A float32 WAV, like the import writes (a peak above 1.0 stays a float sample, never clipped).
fn write_float_wav(path: &Path, channels: usize, samples: &[f32]) -> Result<(), RenderError> {
    let spec = hound::WavSpec {
        channels: channels as u16,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec).map_err(stem_error(path))?;
    for s in samples {
        w.write_sample(*s).map_err(stem_error(path))?;
    }
    w.finalize().map_err(stem_error(path))
}

/// Renders every stem of the saved `song` into a draft for the library at `library` and returns the copy: a new id
/// and title (the title with a " (A, 114 bpm)" style suffix), the key moved, the grid scaled (`scale_time`), levels,
/// roles, groups and the MIDI program kept, `source.from` naming the original. One stem at a time, reporting
/// `Progress` like an import (0 before the first stem, 95 after the last); `cancelled` is checked between stems, and
/// a cancel renders no more. The draft folder is the caller's to save or to remove. The original is never written.
pub fn render_copy(
    song: &Song,
    library: &Path,
    semitones: f32,
    tempo_pct: f64,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<RenderCopy, RenderError> {
    // The new title and id: the suffix carries the moved key (whole semitones, flats) and the tempo at the first
    // downbeat; the id is a unique kebab of the title (SONG-PACKAGE 1).
    let scaled = scale_time(song, tempo_pct);
    let bpm = song.tempo_map.first().expect("a song has a tempo map (SONG-PACKAGE 3)").bpm * tempo_pct / 100.0;
    let bpm = if bpm.fract() == 0.0 { format!("{bpm:.0}") } else { format!("{bpm:.1}") };
    let key = shift_key(song.key.as_deref(), semitones);
    let suffix = match &key {
        Some(k) => format!(" ({k}, {bpm} bpm)"),
        None => format!(" ({bpm} bpm)"),
    };
    let title = format!("{}{}", song.title, suffix);
    let id = crate::unique_song_id(&[&library.join("songs"), &library.join("drafts")], &kebab(&title, "copy"));

    let stems_dir = library.join("drafts").join(&id).join("stems");
    let source_dir = library.join("songs").join(&song.id).join("stems");
    let total = song.stems.len();
    // The draft folder is ours: a cancel or a failure removes everything it wrote (a half song never stays).
    let rendered = (|| -> Result<Vec<String>, RenderError> {
        fs::create_dir_all(&stems_dir)?;
        progress(Progress { stem: None, index: 0, total, percent: 0 });
        let mut warnings = Vec::new();
        for (n, stem) in song.stems.iter().enumerate() {
            if cancelled() {
                return Err(RenderError::Cancelled);
            }
            progress(Progress { stem: Some(stem.name.clone()), index: n + 1, total, percent: (n * 95 / total) as u8 });
            let peak = render_stem(&source_dir.join(&stem.file), &stems_dir.join(&stem.file), tempo_pct, pitch_semitones(stem.role, semitones))?;
            if peak > 1.0 {
                warnings.push(format!("stem {}: peaks above 1.0 ({peak:.2}), kept as float", stem.name));
            }
            progress(Progress { stem: Some(stem.name.clone()), index: n + 1, total, percent: ((n + 1) * 95 / total) as u8 });
        }
        progress(Progress { stem: None, index: total, total, percent: 95 });
        if cancelled() {
            return Err(RenderError::Cancelled);
        }
        Ok(warnings)
    })();
    let warnings = match rendered {
        Ok(warnings) => warnings,
        Err(e) => {
            let _ = fs::remove_dir_all(&stems_dir);
            if let Some(parent) = stems_dir.parent() {
                let _ = fs::remove_dir(parent);
            }
            return Err(e);
        }
    };

    let copy = Song {
        schema: 1,
        id,
        title,
        artist: song.artist.clone(),
        key,
        sample_rate: SAMPLE_RATE,
        length_samples: scaled.length_samples,
        first_downbeat_sample: scaled.first_downbeat,
        tempo_map: scaled.tempo_map,
        // A stem keeps its file name, channels, role, group and the engineer's level, pan, house flag and mute.
        stems: song.stems.clone(),
        sections: scaled.sections,
        midi: song.midi.clone(),
        // The copy is an import job like any other: it came from the original (the id names it).
        source: SongSource { kind: SongSourceKind::Import, from: song.id.clone(), imported_at: today() },
        // A block is a section, a bar and a beat, so the arrangements move with the new grid unchanged
        // (CORE-API 11, 2026-11-30 player phase 5).
        arrangements: song.arrangements.clone(),
    };
    Ok(RenderCopy { song: copy, staged: stems_dir, warnings })
}
