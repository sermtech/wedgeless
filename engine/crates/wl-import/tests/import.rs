//! Behaviour of song import at its public entry points (SONG-PACKAGE sections 1-3), with small generated audio.
use std::collections::BTreeMap;
use std::fs;
use std::hash::{DefaultHasher, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use wl_core::types::StemRole;
use wl_import::{import, import_with, role_from_name, ImportDraft, Progress};

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wl-import").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A sine WAV (16-bit) of `secs` seconds at `rate`.
fn write_wav(path: &Path, rate: u32, channels: u16, secs: f32) {
    let spec = hound::WavSpec { channels, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..(rate as f32 * secs) as usize {
        let v = (0.5 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin() * 32767.0) as i16;
        for _ in 0..channels {
            w.write_sample(v).unwrap();
        }
    }
    w.finalize().unwrap();
}

/// A mono 16-bit 44.1 kHz AIFF of `frames` frames (silence with a constant level).
fn write_aiff(path: &Path, frames: u32) {
    let mut ssnd = Vec::new();
    ssnd.extend_from_slice(&0u32.to_be_bytes());
    ssnd.extend_from_slice(&0u32.to_be_bytes());
    for _ in 0..frames {
        ssnd.extend_from_slice(&8000i16.to_be_bytes());
    }
    let mut comm = Vec::new();
    comm.extend_from_slice(&1i16.to_be_bytes());
    comm.extend_from_slice(&frames.to_be_bytes());
    comm.extend_from_slice(&16i16.to_be_bytes());
    comm.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]); // 44100 as an 80-bit float
    let mut body = b"AIFF".to_vec();
    body.extend_from_slice(b"COMM");
    body.extend_from_slice(&(comm.len() as u32).to_be_bytes());
    body.extend_from_slice(&comm);
    body.extend_from_slice(b"SSND");
    body.extend_from_slice(&(ssnd.len() as u32).to_be_bytes());
    body.extend_from_slice(&ssnd);
    let mut f = fs::File::create(path).unwrap();
    f.write_all(b"FORM").unwrap();
    f.write_all(&(body.len() as u32).to_be_bytes()).unwrap();
    f.write_all(&body).unwrap();
}

fn hash_dir(dir: &Path) -> BTreeMap<String, u64> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            let mut h = DefaultHasher::new();
            h.write(&fs::read(e.path()).unwrap());
            (e.file_name().to_string_lossy().into_owned(), h.finish())
        })
        .collect()
}

fn staged_wav(draft: &ImportDraft, stem: &str) -> (hound::WavSpec, Vec<f32>) {
    let s = draft.song.stems.iter().find(|s| s.name == stem).unwrap();
    let mut r = hound::WavReader::open(draft.staged.join(&s.file)).unwrap();
    let spec = r.spec();
    (spec, r.samples::<f32>().map(|x| x.unwrap()).collect())
}

fn zip_folder(folder: &Path, zip_path: &Path) {
    let mut z = zip::ZipWriter::new(fs::File::create(zip_path).unwrap());
    let mut names: Vec<_> = fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()).collect();
    names.sort();
    for p in names {
        z.start_file(p.file_name().unwrap().to_string_lossy(), zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(&fs::read(&p).unwrap()).unwrap();
    }
    z.finish().unwrap();
}

/// The role names in the 340-name table mapped to Wedgeless roles (module doc of wl-import's roles).
#[test]
fn the_340_name_table_maps_every_name_to_the_wedgeless_role() {
    let table: BTreeMap<String, Option<String>> = serde_json::from_str(include_str!("../data/track_roles_table.json")).unwrap();
    assert_eq!(table.len(), 338); // the copied table (the spec says 340)
    let has = |name: &str, words: &[&str]| {
        let n = name.to_lowercase();
        words.iter().any(|w| n.contains(w))
    };
    let mut wrong = Vec::new();
    for (name, af) in &table {
        let expected = af.as_deref().map(|af| match af {
            "playback.click" if has(name, &["guide", "cue", "count"]) => StemRole::Guide,
            "playback.click" => StemRole::Click,
            "playback.tracks" | "fx.reverb" | "fx.delay" => StemRole::Fx,
            "drums.hihat" if has(name, &["hat", "aux drums"]) => StemRole::Drums,
            "drums.hihat" => StemRole::Percussion,
            "keys.synth" if has(name, &["synth", "moog", "nord", "sampler"]) => StemRole::Synth,
            "keys.piano" | "keys.organ" | "keys.synth" => StemRole::Keys,
            "keys.pads" => StemRole::Pad,
            "bass.amp" | "bass.di" => StemRole::Bass,
            a if a.starts_with("drums.") => StemRole::Drums,
            a if a.starts_with("guitars.") => StemRole::Guitar,
            a if a.starts_with("vocals.") => StemRole::Vocals,
            a if a.starts_with("other.") => StemRole::Other,
            a => panic!("unmapped {a}"),
        });
        let got = role_from_name(name);
        if got != expected {
            wrong.push(format!("{name}: expected {expected:?}, got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{} names differ:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn a_44k_stereo_stem_becomes_48k_with_the_right_length() {
    let src = scratch("rate-src").join("Rate Song 90bpm");
    fs::create_dir_all(&src).unwrap();
    write_wav(&src.join("Keys.wav"), 44_100, 2, 1.0);
    let draft = import(&src, &scratch("rate-lib")).unwrap();
    assert_eq!(draft.song.length_samples, 48_000);
    assert_eq!(draft.song.sample_rate, 48_000);
    let (spec, samples) = staged_wav(&draft, "Keys");
    assert_eq!((spec.sample_rate, spec.channels, spec.sample_format, spec.bits_per_sample), (48_000, 2, hound::SampleFormat::Float, 32));
    assert_eq!(samples.len(), 96_000);
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!((0.45..0.56).contains(&peak), "peak {peak}");
    assert!(draft.warnings.iter().any(|w| w.contains("44100")));
}

#[test]
fn a_converted_stem_keeps_its_timing() {
    // A click at exactly 1.0 s in a 2 s 44.1 kHz stem lands at 1.0 s (frame 48000) after the rate conversion.
    let src = scratch("timing-src").join("Timing Song");
    fs::create_dir_all(&src).unwrap();
    let spec = hound::WavSpec { channels: 1, sample_rate: 44_100, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(src.join("Click.wav"), spec).unwrap();
    for i in 0..88_200 {
        w.write_sample(if i == 44_100 { 30_000i16 } else { 0 }).unwrap();
    }
    w.finalize().unwrap();
    let draft = import(&src, &scratch("timing-lib")).unwrap();
    let (_, samples) = staged_wav(&draft, "Click");
    assert_eq!(samples.len(), 96_000);
    let peak_at = (0..samples.len()).max_by(|&a, &b| samples[a].abs().total_cmp(&samples[b].abs())).unwrap();
    assert!(peak_at.abs_diff(48_000) <= 2, "the click moved to frame {peak_at}");
}

#[test]
fn stems_of_different_lengths_are_padded_to_the_longest() {
    let src = scratch("pad-src").join("Pad Song");
    fs::create_dir_all(&src).unwrap();
    write_wav(&src.join("Drums.wav"), 48_000, 2, 2.0);
    write_wav(&src.join("Bass.wav"), 48_000, 1, 1.0);
    let draft = import(&src, &scratch("pad-lib")).unwrap();
    assert_eq!(draft.song.length_samples, 96_000);
    let (_, drums) = staged_wav(&draft, "Drums");
    let (_, bass) = staged_wav(&draft, "Bass");
    assert_eq!(drums.len(), 96_000 * 2);
    assert_eq!(bass.len(), 96_000);
    assert!(bass[48_000..].iter().all(|s| *s == 0.0));
    assert!(bass[..48_000].iter().any(|s| s.abs() > 0.1));
}

/// `path` cut off `keep` bytes after the start of its audio data (`marker`: the chunk id before it, `skip`: the bytes
/// between that id and the audio); its header still gives the whole length.
fn cut_off(path: &Path, marker: &[u8], skip: usize, keep: usize) {
    let full = fs::read(path).unwrap();
    let start = full.windows(4).position(|w| w == marker).unwrap() + skip;
    fs::write(path, &full[..start + keep]).unwrap();
}

#[test]
fn a_cut_off_stem_imports_what_is_there_then_silence_with_a_warning() {
    let src = scratch("cut-src").join("Cut Song");
    fs::create_dir_all(&src).unwrap();
    write_wav(&src.join("Drums.wav"), 48_000, 2, 2.0);
    // 2 s at 44.1 kHz in the header, 0.5 s (and half a frame) in the file: 1.5 s missing.
    write_wav(&src.join("Overhead.wav"), 44_100, 2, 2.0);
    cut_off(&src.join("Overhead.wav"), b"data", 8, 22_050 * 4 + 2);
    // An AIFF the same way: 1 s in the header, 0.5 s in the file.
    write_aiff(&src.join("Pad.aif"), 44_100);
    cut_off(&src.join("Pad.aif"), b"SSND", 16, 22_050 * 2);
    let draft = import(&src, &scratch("cut-lib")).unwrap();
    assert_eq!(draft.song.length_samples, 96_000);
    let (_, overhead) = staged_wav(&draft, "Overhead");
    assert_eq!(overhead.len(), 96_000 * 2);
    assert!(overhead[..2 * 23_000].iter().any(|s| s.abs() > 0.1), "the audio that is there is kept");
    assert!(overhead[2 * 24_000..].iter().all(|s| *s == 0.0), "the rest is silence");
    let (_, pad) = staged_wav(&draft, "Pad");
    assert_eq!(pad.len(), 96_000);
    assert!(pad[2_000..22_000].iter().all(|s| s.abs() > 0.1));
    assert!(pad[24_000..].iter().all(|s| *s == 0.0));
    let warned = |stem: &str, missing: &str| draft.warnings.iter().any(|w| w.contains(stem) && w.contains("cut off") && w.contains(missing));
    assert!(warned("Overhead", "1.5 s"), "{:?}", draft.warnings);
    assert!(warned("Pad", "0.5 s"), "{:?}", draft.warnings);
    assert!(!draft.warnings.iter().any(|w| w.contains("Drums") && w.contains("cut off")), "{:?}", draft.warnings);
}

#[test]
fn a_stem_broken_another_way_still_fails_the_import() {
    // Cut off inside its header (no audio data chunk at all), or not audio: the import fails and names the stem.
    let cut_in_header = |p: &Path| {
        let full = fs::read(p).unwrap();
        fs::write(p, &full[..30]).unwrap();
    };
    let not_audio = |p: &Path| fs::write(p, b"RIFF this is not a wave file at all").unwrap();
    for (n, broken) in [&cut_in_header as &dyn Fn(&Path), &not_audio].into_iter().enumerate() {
        let src = scratch(&format!("broken-src-{n}")).join("Broken Song");
        fs::create_dir_all(&src).unwrap();
        write_wav(&src.join("Drums.wav"), 48_000, 1, 0.5);
        write_wav(&src.join("Bass.wav"), 48_000, 1, 0.5);
        broken(&src.join("Bass.wav"));
        let err = import(&src, &scratch(&format!("broken-lib-{n}"))).unwrap_err();
        assert!(matches!(&err, wl_import::ImportError::Decode { path, .. } if path == Path::new("Bass")), "{err}");
    }
}

#[test]
fn click_and_guide_stems_never_reach_the_house() {
    let src = scratch("click-src").join("Click Song");
    fs::create_dir_all(&src).unwrap();
    for n in ["Click Track", "Guide", "Drums"] {
        write_wav(&src.join(format!("{n}.wav")), 48_000, 1, 0.5);
    }
    let draft = import(&src, &scratch("click-lib")).unwrap();
    let by = |n: &str| draft.song.stems.iter().find(|s| s.name == n).unwrap();
    for n in ["Click Track", "Guide"] {
        assert!(!by(n).house && by(n).group.is_none(), "{n}");
    }
    assert_eq!(by("Click Track").role, Some(StemRole::Click));
    assert_eq!(by("Guide").role, Some(StemRole::Guide));
    assert!(by("Drums").house);
    assert_eq!(by("Drums").group.as_deref(), Some("drums"));
    assert!(!draft.warnings.iter().any(|w| w.starts_with("needs_review")));
}

#[test]
fn an_unknown_name_gets_the_general_role_other_kept_out_of_the_house_and_named_in_a_warning() {
    let src = scratch("unk-src").join("Unknown Song");
    fs::create_dir_all(&src).unwrap();
    for name in ["Qzx Mystery", "Bass", "10_Trig 1", "31_Singer A", "26_Name C", "07_BassCloseMic1"] {
        write_wav(&src.join(format!("{name}.wav")), 48_000, 1, 0.5);
    }
    let draft = import(&src, &scratch("unk-lib")).unwrap();
    let stem = |name: &str| {
        let s = draft.song.stems.iter().find(|s| s.name == name).unwrap();
        (s.role, s.group.clone(), s.house)
    };
    let other = (Some(StemRole::Other), Some("other".to_string()), false);
    assert_eq!(stem("Qzx Mystery"), other);
    assert_eq!(stem("26_Name C"), other);
    assert_eq!(stem("07_BassCloseMic1"), other, "a choir mic is not the bass guitar");
    assert_eq!(stem("Bass"), (Some(StemRole::Bass), Some("bass".to_string()), true));
    assert_eq!(stem("10_Trig 1"), (Some(StemRole::Drums), Some("drums".to_string()), true));
    assert_eq!(stem("31_Singer A"), (Some(StemRole::Vocals), Some("bgv".to_string()), true));
    assert!(!draft.warnings.iter().any(|w| w.starts_with("needs_review")), "{:?}", draft.warnings);
    let note = draft.warnings.iter().find(|w| w.contains("Qzx Mystery")).expect("a warning names the unrecognised stems");
    assert!(note.contains("26_Name C") && note.contains("07_BassCloseMic1") && !note.contains("Trig"), "{note}");
}

#[test]
fn a_zip_import_equals_the_folder_import() {
    let root = scratch("zip-src");
    let folder = root.join("Zip Song 100bpm");
    fs::create_dir_all(&folder).unwrap();
    write_wav(&folder.join("Drums.wav"), 44_100, 2, 1.0);
    write_wav(&folder.join("Bass.wav"), 48_000, 1, 0.5);
    write_aiff(&folder.join("Keys.aif"), 22_050);
    zip_folder(&folder, &root.join("Zip Song 100bpm.zip"));
    let a = import(&folder, &scratch("zip-lib-a")).unwrap();
    let b = import(&root.join("Zip Song 100bpm.zip"), &scratch("zip-lib-b")).unwrap();
    let (mut sa, mut sb) = (a.song.clone(), b.song.clone());
    sa.source.from.clear();
    sb.source.from.clear();
    assert_eq!(sa, sb);
    assert_eq!(a.warnings, b.warnings);
    assert_eq!(hash_dir(&a.staged), hash_dir(&b.staged));
    assert_eq!(a.song.length_samples, 48_000);
}

#[test]
fn originals_are_unchanged_and_tempo_key_and_title_come_from_the_name() {
    let src = scratch("orig-src").join("Test Song_G_90bpm");
    fs::create_dir_all(&src).unwrap();
    write_wav(&src.join("Drums.wav"), 44_100, 2, 0.5);
    write_wav(&src.join("Guitar.wav"), 48_000, 1, 0.25);
    let before = hash_dir(&src);
    let library = scratch("orig-lib");
    let draft = import(&src, &library).unwrap();
    assert_eq!(hash_dir(&src), before);
    assert_eq!(draft.song.id, "test-song");
    assert_eq!(draft.song.title, "Test Song");
    assert_eq!(draft.song.key.as_deref(), Some("G"));
    assert_eq!(draft.song.tempo_map[0].bpm, 90.0);
    assert!(draft.staged.starts_with(&library));

    let other = scratch("orig-src2").join("Another - Key of Bb - 128 bpm");
    fs::create_dir_all(&other).unwrap();
    write_wav(&other.join("Bass.wav"), 48_000, 1, 0.1);
    let d2 = import(&other, &library).unwrap();
    assert_eq!((d2.song.key.as_deref(), d2.song.tempo_map[0].bpm, d2.song.title.as_str()), (Some("Bb"), 128.0, "Another"));
}

#[test]
fn an_aiff_stem_is_imported_at_48k() {
    let src = scratch("aiff-src").join("Aiff Song");
    fs::create_dir_all(&src).unwrap();
    write_aiff(&src.join("Pad.aiff"), 44_100);
    let draft = import(&src, &scratch("aiff-lib")).unwrap();
    assert_eq!(draft.song.length_samples, 48_000);
    assert_eq!(draft.song.stems[0].role, Some(StemRole::Pad));
    assert_eq!(draft.song.stems[0].group.as_deref(), Some("pads"));
}

#[test]
fn a_reimport_keeps_the_saved_songs_id_and_what_the_engineer_set() {
    let src = scratch("re-src").join("Re Song 100bpm");
    fs::create_dir_all(&src).unwrap();
    write_wav(&src.join("Drums.wav"), 48_000, 1, 2.0);
    write_wav(&src.join("Bass.wav"), 48_000, 1, 2.0);
    let library = scratch("re-lib");
    let first = import(&src, &library).unwrap();
    assert!(!first.updates);
    let mut saved = first.song.clone();
    saved.title = "Renamed".into();
    saved.artist = "Band".into();
    saved.key = Some("A".into());
    saved.first_downbeat_sample = 1234;
    saved.tempo_map[0].bpm = 77.0;
    saved.tempo_map[0].at_sample = 1234;
    let section = |id: &str, start, end| wl_core::types::Section {
        id: id.into(),
        kind: wl_core::types::SectionKind::Verse,
        label: id.into(),
        start_sample: start,
        end_sample: end,
    };
    saved.sections = vec![section("early", 0, 40_000), section("late", 40_000, 96_000)];
    let drums = saved.stems.iter_mut().find(|s| s.name == "Drums").unwrap();
    (drums.role, drums.group, drums.default_db, drums.pan, drums.house) = (Some(StemRole::Percussion), Some("percussion".into()), -3.0, 0.5, false);
    drums.mute = true;

    // The folder changed: Drums is shorter now (the new length is 1 s), Bass is gone, Keys is new.
    fs::remove_file(src.join("Bass.wav")).unwrap();
    write_wav(&src.join("Drums.wav"), 48_000, 1, 1.0);
    write_wav(&src.join("Keys.wav"), 48_000, 1, 1.0);
    let again = import_with(&src, &library, Some(&saved), &mut |_| {}).unwrap();
    assert!(again.updates);
    let s = &again.song;
    assert_eq!((s.id.as_str(), s.title.as_str(), s.artist.as_str(), s.key.as_deref()), (saved.id.as_str(), "Renamed", "Band", Some("A")));
    assert_eq!((s.first_downbeat_sample, s.tempo_map[0].bpm, s.length_samples), (1234, 77.0, 48_000));
    assert_eq!(s.sections.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), ["early"]);
    let by = |n: &str| s.stems.iter().find(|x| x.name == n).unwrap();
    assert_eq!((by("Drums").role, by("Drums").group.as_deref(), by("Drums").default_db, by("Drums").pan, by("Drums").house), (Some(StemRole::Percussion), Some("percussion"), -3.0, 0.5, false));
    assert!(by("Drums").mute && !by("Keys").mute, "a muted stem comes back muted");
    assert_eq!((by("Keys").role, by("Keys").default_db, by("Keys").house), (Some(StemRole::Keys), 0.0, true));
    // Any other import still gets a new unique id, beside the draft that waits (CORE-API 11, 2026-12-01).
    let other = import(&src, &library).unwrap();
    assert_eq!(other.song.id, "re-song-2");
}

#[test]
fn a_second_draft_of_the_same_title_leaves_the_first_drafts_stems_alone() {
    // A ZIP and its unpacked folder, two takes: each import is its own draft until it is saved.
    let src = scratch("same-title-src");
    let library = scratch("same-title-lib");
    let mut drafts = Vec::new();
    for (take, stem) in [("a", "Drums"), ("b", "Bass")] {
        let folder = src.join(take).join("Glory 100bpm");
        fs::create_dir_all(&folder).unwrap();
        write_wav(&folder.join(format!("{stem}.wav")), 48_000, 1, 0.1);
        drafts.push(import(&folder, &library).unwrap());
    }
    assert_ne!(drafts[0].song.id, drafts[1].song.id);
    for draft in &drafts {
        for stem in &draft.song.stems {
            assert!(draft.staged.join(&stem.file).is_file(), "{} of {} is still staged", stem.file, draft.song.id);
        }
    }
}

#[test]
fn a_sample_that_is_not_a_finite_number_fails_the_import_names_the_stem_and_leaves_no_draft() {
    // At 48 kHz (staged as it is) and at 44.1 kHz (it would reach its neighbours through the rate conversion; the last
    // one is finite in the file and would not be after the conversion).
    for (n, (rate, bad)) in
        [(48_000, f32::NAN), (48_000, f32::INFINITY), (44_100, f32::NEG_INFINITY), (44_100, f32::MAX)].into_iter().enumerate()
    {
        let src = scratch(&format!("not-finite-src-{n}")).join("Broken 100bpm");
        fs::create_dir_all(&src).unwrap();
        write_wav(&src.join("Bass.wav"), 48_000, 1, 0.5);
        let spec = hound::WavSpec { channels: 1, sample_rate: rate, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
        let mut w = hound::WavWriter::create(src.join("Drums.wav"), spec).unwrap();
        for i in 0..rate / 2 {
            w.write_sample(if (1_000..1_200).contains(&i) { bad } else { 0.1 }).unwrap();
        }
        w.finalize().unwrap();
        let library = scratch(&format!("not-finite-lib-{n}"));
        let err = import(&src, &library).map(|draft| draft.warnings).expect_err("the import is refused");
        assert!(matches!(&err, wl_import::ImportError::Decode { path, .. } if path == Path::new("Drums")), "{bad}: {err}");
        assert!(!library.join("drafts").join("broken").exists(), "{bad}: the draft is gone, its id is free");
    }
}

#[test]
fn a_zip_entry_over_1_gib_unpacked_is_refused_and_named() {
    let root = scratch("big-entry-src");
    let folder = root.join("Big 100bpm");
    fs::create_dir_all(&folder).unwrap();
    write_wav(&folder.join("Bass.wav"), 48_000, 1, 0.1);
    write_wav(&folder.join("Drums.wav"), 48_000, 1, 0.1);
    let zip_path = root.join("Big 100bpm.zip");
    zip_folder(&folder, &zip_path);
    // The second entry's size in the central directory (its header's bytes 24..28): 1 GiB and one byte.
    let mut bytes = fs::read(&zip_path).unwrap();
    let headers: Vec<usize> = (0..bytes.len() - 4).filter(|&i| &bytes[i..i + 4] == b"PK\x01\x02").collect();
    assert_eq!(headers.len(), 2);
    bytes[headers[1] + 24..headers[1] + 28].copy_from_slice(&((1u32 << 30) + 1).to_le_bytes());
    fs::write(&zip_path, &bytes).unwrap();
    let library = scratch("big-entry-lib");
    let err = import(&zip_path, &library).map(|draft| draft.warnings).expect_err("the import is refused");
    assert!(err.to_string().contains("Drums") && err.to_string().contains("1 GiB"), "{err}");
    assert!(!library.join("drafts").join("big").exists(), "nothing is staged");
}

#[test]
fn an_import_reports_progress_stem_by_stem_and_never_falls() {
    let src = scratch("prog-src").join("Prog Song");
    fs::create_dir_all(&src).unwrap();
    write_wav(&src.join("Drums.wav"), 44_100, 2, 3.0); // long, and its rate is converted
    write_wav(&src.join("Bass.wav"), 48_000, 1, 0.5);
    let mut seen: Vec<Progress> = Vec::new();
    import_with(&src, &scratch("prog-lib"), None, &mut |p| seen.push(p)).unwrap();
    assert_eq!((seen[0].stem.clone(), seen[0].index, seen[0].total, seen[0].percent), (None, 0, 2, 0));
    assert!(seen.windows(2).all(|w| w[0].percent <= w[1].percent), "{seen:?}");
    let mut named: Vec<(String, usize)> = seen.iter().filter_map(|p| p.stem.clone().map(|s| (s, p.index))).collect();
    named.dedup();
    assert_eq!(named, [("Bass".into(), 1), ("Drums".into(), 2)]);
    // The long stem (Drums, 45 to 90 % of two stems) moves while it is converted, in small steps all the way.
    let drums: Vec<u8> = seen.iter().filter(|p| p.stem.as_deref() == Some("Drums")).map(|p| p.percent).collect();
    assert!(drums.iter().any(|&p| p > 45 && p < 90), "{seen:?}");
    assert!(drums.windows(2).all(|w| w[1] - w[0] <= 2), "{drums:?}");
    // Each call inside a stem raises the percent: no more calls than percent steps, stem starts and ends.
    assert!(seen.len() <= 100 + 2 * 2 + 2, "{} calls", seen.len());
    let last = seen.last().unwrap();
    assert_eq!((last.stem.clone(), last.index, last.total), (None, 2, 2));
    assert!((90..100).contains(&last.percent));
}
