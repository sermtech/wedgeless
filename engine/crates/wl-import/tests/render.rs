//! Behaviour of the offline render of a song copy in another key or tempo (CORE-API 11, 2026-11-30 phase 6), with
//! small generated audio. The copy's stems stay aligned (an impulse train), the pitch moves as asked (drums, click
//! and percussion never), the output is float and never clipped, and the grid (tempo map on bar lines, sections,
//! first downbeat, length) and the key move by the contract.
use std::collections::BTreeMap;
use std::fs;
use std::hash::{DefaultHasher, Hasher};
use std::path::{Path, PathBuf};

use wl_core::library::{check_song, default_library};
use wl_core::timing::Timeline;
use wl_core::types::{SectionKind, Song, SongSource, SongSourceKind, Stem, StemRole, TempoEntry, TimeSig, SAMPLE_RATE};
use wl_import::{pitch_semitones, render_copy, render_stem, scale_time, shift_key};

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wl-render").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A WAV of one channel's samples (the same signal on every channel); `bits` 32 is float, 16 is int.
fn write_stem(path: &Path, channels: u16, bits: u16, samples: &[f32]) {
    let spec = hound::WavSpec {
        channels,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: bits,
        sample_format: if bits == 32 { hound::SampleFormat::Float } else { hound::SampleFormat::Int },
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..samples.len() / channels as usize {
        for c in 0..channels as usize {
            if bits == 32 {
                w.write_sample(samples[i * channels as usize + c]).unwrap();
            } else {
                w.write_sample((samples[i * channels as usize + c].clamp(-1.0, 1.0) * 32767.0) as i16).unwrap();
            }
        }
    }
    w.finalize().unwrap();
}

fn read_stem(path: &Path) -> (hound::WavSpec, Vec<f32>) {
    let mut r = hound::WavReader::open(path).unwrap();
    let spec = r.spec();
    let scale = if spec.sample_format == hound::SampleFormat::Float {
        1.0
    } else {
        1.0 / (1i64 << (spec.bits_per_sample - 1)) as f32
    };
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().map(|s| s.unwrap()).collect(),
        hound::SampleFormat::Int => r.samples::<i32>().map(|s| s.unwrap() as f32 * scale).collect(),
    };
    (spec, samples)
}

/// An impulse (a full-scale sample) every `every` frames, `frames` long.
fn impulses(frames: usize, every: usize) -> Vec<f32> {
    let mut out = vec![0.0; frames];
    out.iter_mut().enumerate().for_each(|(i, s)| *s = if i % every == 0 { 1.0 } else { 0.0 });
    out
}

/// A sine of `hz` at `amp`.
fn sine(frames: usize, hz: f32, amp: f32) -> Vec<f32> {
    (0..frames)
        .map(|i| amp * (2.0 * std::f32::consts::PI * hz * i as f32 / SAMPLE_RATE as f32).sin())
        .collect()
}

/// The frequency over the middle `window` seconds by zero crossings, within `cents` of `want`.
fn assert_pitch(path: &Path, want: f32, cents: f32) {
    let (_, samples) = read_stem(path);
    let from = samples.len() / 10;
    let to = samples.len() - from;
    let crossings = samples[from..to].windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f64;
    let secs = (to - from) as f64 / SAMPLE_RATE as f64;
    let hz = (crossings / secs) as f32;
    let off = 1200.0 * (hz as f64 / want as f64).log2() as f32;
    assert!(off.abs() <= cents, "{path:?}: {hz} Hz, {off} cents off {want} Hz");
}

/// A saved song in `library`: `songs/<id>/song.json` and its stems (the same signal on every channel), with the
/// roles, levels and pan asked for as `(name, role, signal)`.
fn saved_song(library: &Path, id: &str, title: &str, key: Option<&str>, bpm: f64, stems: &[(&str, StemRole, Vec<f32>)]) -> Song {
    let dir = library.join("songs").join(id);
    fs::create_dir_all(dir.join("stems")).unwrap();
    let mut length = 0;
    let mut files = Vec::new();
    for (name, _, signal) in stems {
        let file = format!("{}.wav", name.replace(' ', "-").to_lowercase());
        write_stem(&dir.join("stems").join(&file), 1, 32, signal);
        length = length.max(signal.len());
        files.push(file);
    }
    let stems: Vec<Stem> = stems
        .iter()
        .zip(&files)
        .map(|((name, role, _), file)| Stem {
            id: name.replace(' ', "-").to_lowercase(),
            file: file.clone(),
            name: (*name).to_string(),
            channels: 1,
            role: Some(*role),
            group: wl_import::group_for_role(*role),
            default_db: -3.0,
            pan: 0.5,
            house: !matches!(role, StemRole::Click | StemRole::Guide),
            mute: false,
        })
        .collect();
    let song = Song {
        schema: 1,
        id: id.to_string(),
        title: title.to_string(),
        artist: String::new(),
        key: key.map(str::to_string),
        sample_rate: SAMPLE_RATE,
        length_samples: length as u64,
        first_downbeat_sample: 0,
        tempo_map: vec![TempoEntry { at_sample: 0, bpm, ts: TimeSig(4, 4) }],
        stems,
        sections: vec![],
        midi: wl_core::types::SongMidi { program: None },
        source: SongSource { kind: SongSourceKind::Import, from: "the folder".into(), imported_at: "2026-11-30".into() },
        arrangements: Vec::new(),
    };
    fs::write(dir.join("song.json"), serde_json::to_vec_pretty(&song).unwrap()).unwrap();
    song
}

fn hash_dir(dir: &Path) -> BTreeMap<String, u64> {
    fn walk(dir: &Path, out: &mut BTreeMap<String, u64>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                let mut h = DefaultHasher::new();
                h.write(&fs::read(&p).unwrap());
                out.insert(p.display().to_string(), h.finish());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, &mut out);
    out
}

const SECONDS: usize = SAMPLE_RATE as usize;

#[test]
fn an_impulse_train_lands_on_time_and_every_stem_is_the_same_length() {
    let dir = scratch("impulses");
    let mono = dir.join("mono.wav");
    write_stem(&mono, 1, 32, &impulses(6 * SECONDS, SECONDS / 2));
    let stereo = dir.join("stereo.wav");
    // A different format, width and content: the alignment and the length must be the same for every stem. The
    // signal is interleaved.
    let half = impulses(6 * SECONDS, SECONDS / 2).into_iter().map(|s| s * 0.5);
    write_stem(&stereo, 2, 16, &half.flat_map(|s| [s, s]).collect::<Vec<_>>());

    let out_mono = dir.join("mono-out.wav");
    let out_stereo = dir.join("stereo-out.wav");
    render_stem(&mono, &out_mono, 95.0, 2.0).unwrap();
    render_stem(&stereo, &out_stereo, 95.0, 2.0).unwrap();

    let want_len = ((6 * SECONDS) as f64 * 100.0 / 95.0).round() as usize;
    for out in [&out_mono, &out_stereo] {
        let (spec, samples) = read_stem(out);
        assert_eq!(spec.sample_rate, 48000);
        assert_eq!(samples.len() / spec.channels as usize, want_len, "{out:?}");
    }
    // Every impulse lands within 1 ms (48 frames) of its scaled position round(p * 100 / 95).
    let (_, samples) = read_stem(&out_mono);
    for k in 1..12 {
        let want = (k as f64 * (SECONDS / 2) as f64 * 100.0 / 95.0).round() as usize;
        let lo = want.saturating_sub(480);
        let hi = (want + 480).min(samples.len());
        let (peak, at) = samples[lo..hi].iter().enumerate().fold((0.0f32, lo), |b, (i, s)| (b.0.max(*s), if *s > b.0 { lo + i } else { b.1 }));
        assert!((at as i64 - want as i64).abs() <= 48, "impulse {k}: landed at {at}, wanted {want}");
        assert!(peak > 0.3, "impulse {k}: no peak near frame {want}");
    }
}

#[test]
fn a_60s_sine_keeps_its_pitch_at_tempo_90_and_moves_2_semitones_at_plus_2() {
    let dir = scratch("pitch");
    let input = dir.join("sine.wav");
    write_stem(&input, 1, 32, &sine(60 * SECONDS, 440.0, 0.5));

    let slow = dir.join("slow.wav");
    render_stem(&input, &slow, 90.0, 0.0).unwrap();
    assert_pitch(&slow, 440.0, 5.0);

    let up = dir.join("up.wav");
    render_stem(&input, &up, 100.0, 2.0).unwrap();
    assert_pitch(&up, 440.0 * 2.0f32.powf(2.0 / 12.0), 5.0);
}

#[test]
fn drums_click_and_percussion_stretch_without_the_pitch_shift() {
    // The rule as the song feels it: a +2 render keeps the drums', click's and percussion's pitch and moves the
    // rest (CORE-API 11 phase 6: "stretched but never pitch shifted").
    assert_eq!(pitch_semitones(Some(StemRole::Drums), 2.0), 0.0);
    assert_eq!(pitch_semitones(Some(StemRole::Click), 2.0), 0.0);
    assert_eq!(pitch_semitones(Some(StemRole::Percussion), 2.0), 0.0);
    assert_eq!(pitch_semitones(Some(StemRole::Vocals), 2.0), 2.0);
    assert_eq!(pitch_semitones(Some(StemRole::Guide), 2.0), 2.0);
    assert_eq!(pitch_semitones(None, 2.0), 2.0);

    let dir = scratch("roles");
    let library = dir.join("library");
    let song = saved_song(
        &library,
        "tone-song",
        "Tone Song",
        Some("G"),
        120.0,
        &[
            ("Drums", StemRole::Drums, sine(4 * SECONDS, 1000.0, 0.5)),
            ("Click", StemRole::Click, sine(4 * SECONDS, 1000.0, 0.5)),
            ("Lead Vocals", StemRole::Vocals, sine(4 * SECONDS, 440.0, 0.5)),
        ],
    );
    let copy = render_copy(&song, &library, 2.0, 100.0, &mut |_| {}, &|| false).unwrap();
    for stem in &copy.song.stems {
        let out = copy.staged.join(&stem.file);
        if matches!(stem.role, Some(StemRole::Drums) | Some(StemRole::Click)) {
            assert_pitch(&out, 1000.0, 5.0);
        } else {
            assert_pitch(&out, 440.0 * 2.0f32.powf(2.0 / 12.0), 5.0);
        }
    }
}

#[test]
fn the_output_is_float_and_never_clipped() {
    let dir = scratch("peak");
    // A full-scale int16 sine renders above 1.0 (the stretch overshoots): the file stays float and holds it.
    let input = dir.join("loud.wav");
    write_stem(&input, 1, 16, &sine(4 * SECONDS, 440.0, 1.0));
    let out = dir.join("loud-out.wav");
    let peak = render_stem(&input, &out, 100.0, 2.0).unwrap();
    let (spec, samples) = read_stem(&out);
    assert_eq!((spec.sample_format, spec.bits_per_sample), (hound::SampleFormat::Float, 32));
    let true_peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(true_peak > 1.0, "the overshoot was lost: {true_peak}");
    assert_eq!(peak, true_peak, "the returned peak is the file's real peak, not a clipped one");
}

#[test]
fn the_grid_scales_and_the_tempo_map_stays_on_bar_lines() {
    let dir = scratch("grid");
    let library = dir.join("library");
    let mut song = saved_song(&library, "grid-song", "Grid Song", Some("G"), 120.0, &[("Keys", StemRole::Keys, sine(SECONDS, 440.0, 0.5))]);
    // A pickup, a mid-song tempo change on a bar line of the segment before it, and sections.
    song.first_downbeat_sample = 48000;
    song.tempo_map = vec![
        TempoEntry { at_sample: 48000, bpm: 120.0, ts: TimeSig(4, 4) },
        TempoEntry { at_sample: 48000 + 3 * 192000, bpm: 90.0, ts: TimeSig(3, 4) },
    ];
    song.sections = vec![
        wl_core::types::Section { id: "a".into(), kind: SectionKind::Verse, label: "Verse".into(), start_sample: 48000, end_sample: 48000 + 3 * 192000 },
        wl_core::types::Section { id: "b".into(), kind: SectionKind::Chorus, label: "Chorus".into(), start_sample: 48000 + 3 * 192000, end_sample: song.length_samples },
    ];

    let scaled = scale_time(&song, 95.0);
    let f = 100.0 / 95.0;
    assert_eq!(scaled.first_downbeat, (48000.0f64 * f).round() as u64);
    assert_eq!(scaled.length_samples, (song.length_samples as f64 * f).round() as u64);
    assert_eq!(scaled.tempo_map[0].at_sample, scaled.first_downbeat);
    assert_eq!(scaled.tempo_map[0].bpm, 114.0);
    assert_eq!(scaled.tempo_map[1].bpm, 85.5);
    for (old, new) in song.sections.iter().zip(&scaled.sections) {
        assert_eq!(new.start_sample, (old.start_sample as f64 * f).round() as u64);
        assert_eq!(new.end_sample, (old.end_sample as f64 * f).round() as u64);
    }
    // The scaled map is a legal one: every later entry sits ON a bar line of the segment before it (the unscaled
    // one does not, so the snapping is what carries the rule).
    let scaled_song = Song { tempo_map: scaled.tempo_map.clone(), first_downbeat_sample: scaled.first_downbeat, ..song.clone() };
    assert!(Timeline::new(&scaled_song).is_ok());
    assert!(Timeline::new(&song).is_ok());

    // 125 % (the fast end) scales too.
    let fast = scale_time(&song, 125.0);
    assert_eq!(fast.tempo_map[0].bpm, 150.0);
    assert_eq!(fast.length_samples, (song.length_samples as f64 * 0.8).round() as u64);
}

#[test]
fn the_key_moves_by_semitones_with_flat_names() {
    assert_eq!(shift_key(Some("G"), 2.0).as_deref(), Some("A"));
    assert_eq!(shift_key(Some("F#"), 1.0).as_deref(), Some("G"));
    assert_eq!(shift_key(Some("Bb"), -1.0).as_deref(), Some("A"));
    assert_eq!(shift_key(Some("Db"), -1.0).as_deref(), Some("C"));
    assert_eq!(shift_key(Some("Am"), 2.0).as_deref(), Some("Bm"));
    assert_eq!(shift_key(Some("G"), -6.0).as_deref(), Some("Db"));
    assert_eq!(shift_key(Some("G"), 6.0).as_deref(), Some("Db"));
    assert_eq!(shift_key(None, 2.0), None);
    // A fraction of a semitone has no note name: the display key stays as it is.
    assert_eq!(shift_key(Some("G"), 0.5).as_deref(), Some("G"));
    assert_eq!(shift_key(Some("not a key"), 2.0).as_deref(), Some("not a key"));
}

#[test]
fn the_copy_is_a_new_song_and_the_original_is_untouched() {
    let dir = scratch("copy");
    let library = dir.join("library");
    let song = saved_song(
        &library,
        "orig-song",
        "Orig Song",
        Some("G"),
        120.0,
        &[("Drums", StemRole::Drums, impulses(4 * SECONDS, SECONDS / 2)), ("Keys", StemRole::Keys, sine(4 * SECONDS, 440.0, 0.5))],
    );
    // A waveform the original's folder holds: it is never copied (it belongs to the old stems).
    fs::write(library.join("songs/orig-song/waveform.json"), r#"{"length_samples":1,"bins":1,"peaks":[1]}"#).unwrap();
    let before = hash_dir(&library.join("songs/orig-song"));

    let mut seen = Vec::new();
    let copy = render_copy(&song, &library, 2.0, 95.0, &mut |p| seen.push(p), &|| false).unwrap();
    let copy_song = copy.song;

    // A new id and title as the contract says (title + " (A, 114 bpm)" style suffix), the key moved.
    assert_ne!(copy_song.id, "orig-song");
    assert!(!library.join("songs").join(&copy_song.id).exists(), "the copy is not in the library yet");
    assert_eq!(copy_song.title, "Orig Song (A, 114 bpm)");
    assert_eq!(copy_song.key.as_deref(), Some("A"));
    assert_eq!(copy_song.source.from, "orig-song");
    assert_eq!(copy_song.source.kind, SongSourceKind::Import);
    // The time data on the new grid, and every stem exactly the new length.
    assert_eq!(copy_song.length_samples, ((4 * SECONDS) as f64 * 100.0 / 95.0).round() as u64);
    assert_eq!(copy_song.sample_rate, SAMPLE_RATE);
    assert!(Timeline::new(&copy_song).is_ok(), "the copy loads");
    assert!(check_song(&copy_song, &default_library()).is_ok(), "the copy passes check_song");
    for (old, new) in song.stems.iter().zip(&copy_song.stems) {
        assert_eq!(new.channels, old.channels);
        assert_eq!(new.role, old.role, "roles kept");
        assert_eq!(new.group, old.group, "groups kept");
        assert_eq!(new.house, old.house, "house flags kept");
        assert_eq!(new.default_db, old.default_db, "levels kept");
        assert_eq!(new.pan, old.pan, "pan kept");
        let (_, samples) = read_stem(&copy.staged.join(&new.file));
        assert_eq!(samples.len() as u64, copy_song.length_samples);
    }
    // The waveform stayed behind.
    assert!(!copy.staged.join("waveform.json").exists());
    // The original is byte-identical.
    assert_eq!(hash_dir(&library.join("songs/orig-song")), before);
    // Progress rose from before the first stem to after the last.
    assert_eq!(seen.first().map(|p| (p.stem.clone(), p.percent)), Some((None, 0)));
    assert!(seen.windows(2).all(|w| w[0].percent <= w[1].percent), "{seen:?}");
    assert_eq!(seen.last().map(|p| (p.stem.clone(), p.total, p.index)), seen.iter().rev().find(|p| p.stem.is_some()).map(|p| (None, p.total, p.index)));
    assert_eq!(seen.last().unwrap().total, 2);
}
