//! A song's waveform (CORE-API 11, 2026-11-27): the `peaks` of `song.waveform`.

use crate::{decode_err, ImportError};
use std::path::Path;
use wl_core::types::{Song, StemRole, Waveform};

/// How many peaks a waveform holds (CORE-API 11).
pub const WAVEFORM_BINS: u32 = 1000;

/// How many frames of a stem are read between two calls of `go_on`: a second.
const FRAMES_AT_ONCE: u64 = 48_000;

/// The waveform of `song` from the stem files in `stems` (its folder's `stems/`): `WAVEFORM_BINS` peaks, each the
/// loudest absolute sample of any stem except click and guide in that equal slice of the song, scaled 1.0 -> 255.
/// It reads every stem, gigabytes for a big song: `go_on` is called after each second of a stem, where the caller may
/// give way to other work, and false ends it (`ImportError::Stopped`).
pub fn waveform(song: &Song, stems: &Path, go_on: &mut dyn FnMut() -> bool) -> Result<Waveform, ImportError> {
    let bins = WAVEFORM_BINS as usize;
    let length = song.length_samples;
    let mut loudest = vec![0f32; bins];
    for stem in &song.stems {
        if matches!(stem.role, Some(StemRole::Click | StemRole::Guide)) {
            continue;
        }
        let path = stems.join(&stem.file);
        let mut reader = hound::WavReader::open(&path).map_err(|e| decode_err(&path, e))?;
        let channels = reader.spec().channels.max(1) as usize;
        let mut samples = reader.samples::<f32>();
        let mut frame = 0u64;
        'stem: loop {
            for _ in 0..channels {
                let Some(sample) = samples.next() else { break 'stem };
                let sample = sample.map_err(|e| decode_err(&path, e))?;
                if length == 0 {
                    continue;
                }
                let bin = (frame * bins as u64 / length) as usize;
                if let Some(peak) = loudest.get_mut(bin) {
                    *peak = peak.max(sample.abs());
                }
            }
            frame += 1;
            if frame % FRAMES_AT_ONCE == 0 && !go_on() {
                return Err(ImportError::Stopped);
            }
        }
    }
    let peaks = loudest.iter().map(|p| (p * 255.0).round().clamp(0.0, 255.0) as u8).collect();
    Ok(Waveform { length_samples: length, bins: WAVEFORM_BINS, peaks })
}
