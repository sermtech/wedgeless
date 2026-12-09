//! Shared helpers for the wl-audio behaviour tests: a NullBackend rig, small songs written as WAV files, patches,
//! mixes, packet decoding and levels.
#![allow(dead_code)]

use bytes::Bytes;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};
use wl_audio::{spawn_engine, EngineCommand, EngineConfig, EngineEvent, EngineHandle, NullBackend, NullDriver, Reply, ReplyRx};
use wl_core::packet::{self, Header};
use wl_core::timing::Timeline;
use wl_core::transport::{Catalog, CatalogSong};
use wl_core::types::*;

pub const BLOCK: usize = 128;
pub const RATE: usize = 48_000;

pub fn temp_dir(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join("wl-audio-tests").join(format!("{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn device() -> Device {
    Device { driver: Driver::Asio, input_name: "Null".into(), output_name: "Null".into(), block: 128, exclusive: None }
}

/// The device the patch names as the Windows default device (CORE-API 11, 2026-11-30): an endpoint of the moment.
pub fn windows_default() -> Device {
    Device { driver: Driver::Wasapi, input_name: WINDOWS_DEFAULT.into(), output_name: WINDOWS_DEFAULT.into(), block: 128, exclusive: None }
}

/// The device status of an engine that runs, with nothing to say about it.
pub fn running_status() -> DeviceStatus {
    DeviceStatus { ok: true, reason: None, message: None, opened: None }
}

pub fn input(n: u32, stereo: bool) -> PatchInput {
    PatchInput { input: n, name: format!("In {n}"), role: "other".into(), color: None, stereo }
}

pub fn output(out: u32, stereo: bool, kind: OutputKind, source: &str) -> PatchOutput {
    PatchOutput { out, stereo, kind, source: source.parse().unwrap() }
}

pub fn patch(inputs: Vec<PatchInput>, outputs: Vec<PatchOutput>, house_delay_ms: f32) -> Patch {
    Patch { schema: 1, device: device(), inputs, outputs, house_delay_ms, confirmed: None }
}

/// The patch with server-recorded confirms for these (out, source) pairs.
pub fn confirmed(mut p: Patch, list: &[(u32, &str)]) -> Patch {
    p.confirmed = Some(
        list.iter()
            .map(|(out, src)| Confirmation { out: *out, source: src.parse().unwrap(), at: "2026-11-26T10:00:00Z".into() })
            .collect(),
    );
    p
}

pub fn mix(sends: &[(&str, f32)], master_db: f32) -> Mix {
    Mix {
        sends: sends.iter().map(|(s, db)| (s.parse().unwrap(), SendState { db: Some(*db), mute: false, pan: 0.0 })).collect(),
        me: Vec::new(),
        master_db: Some(master_db),
        tone: Tone::Natural,
        ceiling_db: -6.0,
        buffer: BufferMode::Balanced,
    }
}

pub fn safety(ceiling_db: f32, fade_in_ms: u32) -> Safety {
    Safety { ceiling_db, safe_start_db: -20.0, fade_in_ms }
}

pub fn musician(id: &str) -> Musician {
    Musician { id: id.into(), name: id.into(), role: Role::Musician }
}

pub fn stem(id: &str, role: StemRole, group: Option<&str>, house: bool, channels: u8) -> Stem {
    Stem {
        id: id.into(),
        file: format!("{id}.wav"),
        name: id.into(),
        channels,
        role: Some(role),
        group: group.map(str::to_string),
        default_db: 0.0,
        pan: 0.0,
        house,
        mute: false,
    }
}

/// A song at `bpm` in 4/4 from sample 0 with these sections (id, kind, start, end).
pub fn song(id: &str, length: u64, bpm: f64, sections: &[(&str, SectionKind, u64, u64)], stems: Vec<Stem>) -> Song {
    Song {
        schema: 1,
        id: id.into(),
        title: id.into(),
        artist: String::new(),
        key: None,
        sample_rate: 48_000,
        length_samples: length,
        first_downbeat_sample: 0,
        tempo_map: vec![TempoEntry { at_sample: 0, bpm, ts: TimeSig(4, 4) }],
        stems,
        sections: sections
            .iter()
            .map(|&(id, kind, start, end)| Section { id: id.into(), kind, label: id.into(), start_sample: start, end_sample: end })
            .collect(),
        midi: SongMidi { program: None },
        source: SongSource { kind: SongSourceKind::Import, from: "test".into(), imported_at: "2026-11-26".into() },
        arrangements: Vec::new(),
    }
}

/// Writes `<library>/songs/<song>/stems/<stem>.wav` (float32, 48 kHz); `f(frame, channel)` gives each sample.
pub fn write_stem(library: &Path, song: &Song, stem_id: &str, f: impl Fn(usize, usize) -> f32) {
    let stem = song.stems.iter().find(|s| s.id == stem_id).unwrap();
    let dir = library.join("songs").join(&song.id).join("stems");
    std::fs::create_dir_all(&dir).unwrap();
    let spec = hound::WavSpec { channels: stem.channels as u16, sample_rate: 48_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(dir.join(&stem.file), spec).unwrap();
    for frame in 0..song.length_samples as usize {
        for ch in 0..stem.channels as usize {
            w.write_sample(f(frame, ch)).unwrap();
        }
    }
    w.finalize().unwrap();
}

pub fn catalog(songs: Vec<Song>, setlists: Vec<Setlist>) -> Arc<Catalog> {
    Arc::new(Catalog {
        songs: songs
            .into_iter()
            .map(|song| {
                let timeline = Timeline::new(&song).unwrap();
                Arc::new(CatalogSong::new(song, timeline))
            })
            .collect(),
        setlists: setlists.into_iter().map(Arc::new).collect(),
    })
}

pub fn setlist(id: &str, song_id: &str, count_in_bars: u8) -> Setlist {
    Setlist {
        schema: 1,
        id: id.into(),
        name: id.into(),
        items: vec![SetlistItem {
            id: "i1".into(),
            song_id: song_id.into(),
            count_in_bars,
            start_section: None,
            transition: Transition::Stop,
            transition_ms: None,
            end_section: None,
            arrangement_id: None,
            notes: String::new(),
        }],
    }
}

/// A state with these musicians (all with the same safety) and mixes.
pub fn state(p: Patch, musicians: &[(&str, Mix, Safety)]) -> SavedState {
    let mut s = SavedState::fresh();
    s.patch = Some(p);
    for (id, m, sf) in musicians {
        s.musicians.push(musician(id));
        s.mixes.insert(id.to_string(), m.clone());
        s.safety.musicians.insert(id.to_string(), *sf);
    }
    s
}

/// A sine of `freq` Hz and peak `amp` at global frame `frame`.
pub fn sine(frame: usize, freq: f64, amp: f32) -> f32 {
    (amp as f64 * (2.0 * std::f64::consts::PI * freq * frame as f64 / RATE as f64).sin()) as f32
}

pub type InputFn = Box<dyn Fn(usize, usize) -> f32>;

/// An engine on a NullBackend, rendered block by block from the test thread.
pub struct Rig {
    pub engine: EngineHandle,
    pub driver: NullDriver,
    pub ins: usize,
    pub outs: usize,
    pub events: broadcast::Receiver<EngineEvent>,
    frame: Cell<usize>,
    input: InputFn,
}

impl Rig {
    pub fn new(state: SavedState, catalog: Arc<Catalog>, library: PathBuf, ins: u32, outs: u32, input: InputFn) -> Rig {
        Rig::spawn(state, catalog, library, ins, outs, input, 4096)
    }

    /// A rig whose report ring holds only `reports` reports: the audio thread can outrun the control thread and a
    /// report is lost (CORE-API 11, 2026-12-01).
    pub fn with_reports(
        state: SavedState,
        catalog: Arc<Catalog>,
        library: PathBuf,
        ins: u32,
        outs: u32,
        input: InputFn,
        reports: usize,
    ) -> Rig {
        Rig::spawn(state, catalog, library, ins, outs, input, reports)
    }

    fn spawn(
        state: SavedState,
        catalog: Arc<Catalog>,
        library: PathBuf,
        ins: u32,
        outs: u32,
        input: InputFn,
        reports: usize,
    ) -> Rig {
        let (backend, driver) = NullBackend::new(ins, outs);
        Rig::on(backend, driver, state, catalog, library, ins, outs, input, reports)
    }

    /// A rig whose Windows default device opens `endpoint` (`None`: this PC has no default output). Nothing real
    /// opens: the check answers with that name (CORE-API 11, 2026-11-30).
    pub fn on_windows_default(
        state: SavedState,
        catalog: Arc<Catalog>,
        library: PathBuf,
        ins: u32,
        outs: u32,
        input: InputFn,
        endpoint: Option<&str>,
    ) -> Rig {
        let (backend, driver) = NullBackend::new(ins, outs);
        driver.set_default_endpoint(endpoint);
        Rig::on(backend, driver, state, catalog, library, ins, outs, input, 4096)
    }

    fn on(
        backend: NullBackend,
        driver: NullDriver,
        state: SavedState,
        catalog: Arc<Catalog>,
        library: PathBuf,
        ins: u32,
        outs: u32,
        input: InputFn,
        reports: usize,
    ) -> Rig {
        let config = EngineConfig { block_frames: 128, state, catalog, library, phone_queue: 100_000, report_queue: reports };
        let engine = spawn_engine(config, backend).expect("engine starts");
        let events = engine.events();
        Rig { engine, driver, ins: ins as usize, outs: outs as usize, events, frame: Cell::new(0), input }
    }

    /// Sends a command and waits for its answer (not for transport commands: those answer after a render).
    pub fn ok(&self, cmd: EngineCommand) {
        let reply: Reply = self.engine.send(cmd).blocking_recv().expect("engine answers");
        reply.expect("command accepted");
    }

    pub fn send(&self, cmd: EngineCommand) -> ReplyRx {
        self.engine.send(cmd)
    }

    pub fn transport(&self, cmd: TransportCmd) -> ReplyRx {
        self.engine.send(EngineCommand::Transport { cmd, by: "test".into() })
    }

    /// The device input of the next `blocks` blocks.
    pub fn next_input(&self, blocks: usize) -> Vec<f32> {
        let start = self.frame.get();
        let mut v = Vec::with_capacity(blocks * BLOCK * self.ins);
        for f in start..start + blocks * BLOCK {
            for ch in 0..self.ins {
                v.push((self.input)(f, ch));
            }
        }
        self.frame.set(start + blocks * BLOCK);
        v
    }

    /// Renders `blocks` blocks in pieces of 32, flushing before each piece (the stem reader keeps up, every
    /// command sent so far applies).
    pub fn render(&self, blocks: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(blocks * BLOCK * self.outs);
        let mut left = blocks;
        while left > 0 {
            let n = left.min(32);
            self.engine.flush();
            let input = self.next_input(n);
            let part = self.driver.render(n, &input);
            assert_eq!(part.len(), n * BLOCK * self.outs, "the device is running");
            out.extend(part);
            left -= n;
        }
        out
    }

    pub fn shutdown(&self) {
        self.engine.shutdown();
    }
}

/// Channel `ch` of interleaved output.
pub fn channel(out: &[f32], outs: usize, ch: usize) -> Vec<f32> {
    out.chunks(outs).map(|f| f[ch]).collect()
}

/// The next `n` packets of a phone stream (waits up to 20 s), decoded: header and interleaved stereo samples.
pub fn packets(rx: &mut mpsc::Receiver<Bytes>, n: usize) -> Vec<(Header, Vec<f32>)> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut v = Vec::with_capacity(n);
    while v.len() < n {
        match rx.try_recv() {
            Ok(b) => v.push(decode(&b)),
            Err(mpsc::error::TryRecvError::Empty) => {
                assert!(Instant::now() < deadline, "only {} of {n} packets arrived", v.len());
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(e) => panic!("phone stream ended after {} packets: {e}", v.len()),
        }
    }
    v
}

pub fn decode(b: &Bytes) -> (Header, Vec<f32>) {
    let (h, pcm) = packet::decode(b).expect("a valid packet");
    let mut s = vec![0.0; pcm.len() / 2];
    packet::read_pcm(pcm, &mut s);
    (h, s)
}

pub fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / x.len() as f64).sqrt() as f32
}

pub fn db(ratio: f32) -> f32 {
    20.0 * ratio.log10()
}

pub fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0.0f32, |m, v| m.max(v.abs()))
}

/// Waits for the first event that `pick` accepts.
pub fn wait_event<T>(rx: &mut broadcast::Receiver<EngineEvent>, secs: u64, mut pick: impl FnMut(&EngineEvent) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        match rx.try_recv() {
            Ok(e) => {
                if let Some(t) = pick(&e) {
                    return t;
                }
            }
            Err(broadcast::error::TryRecvError::Empty) => {
                assert!(Instant::now() < deadline, "the event did not come within {secs} s");
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(e) => panic!("event stream: {e}"),
        }
    }
}

pub fn no_input() -> InputFn {
    Box::new(|_, _| 0.0)
}

pub fn sends_db(pairs: &[(&str, f32)]) -> BTreeMap<String, f32> {
    pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

/// Writes `<library>/pads/<pad_id>/<key>.wav` (float32, 48 kHz, `channels`, `frames` long); `f(frame, channel)` gives
/// each sample (CORE-API 11, 2026-11-30).
pub fn write_pad(library: &Path, pad_id: &str, key: &str, channels: u16, frames: usize, f: impl Fn(usize, usize) -> f32) {
    let dir = library.join("pads").join(pad_id);
    std::fs::create_dir_all(&dir).unwrap();
    let spec = hound::WavSpec { channels, sample_rate: 48_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(dir.join(format!("{key}.wav")), spec).unwrap();
    for frame in 0..frames {
        for ch in 0..channels as usize {
            w.write_sample(f(frame, ch)).unwrap();
        }
    }
    w.finalize().unwrap();
}

/// Writes `<library>/cues/<pack>/<word>.wav`, a 48 kHz mono word of `seconds` (CORE-API 11, 2026-11-30 player phase 5).
pub fn write_cue_word(library: &Path, pack: &str, word: &str, seconds: f32, f: impl Fn(usize) -> f32) {
    let dir = library.join("cues").join(pack);
    std::fs::create_dir_all(&dir).unwrap();
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(dir.join(format!("{word}.wav")), spec).unwrap();
    for i in 0..(seconds * RATE as f32) as usize {
        w.write_sample(f(i)).unwrap();
    }
    w.finalize().unwrap();
}

/// The cues' settings as `settings.set {player: {cues}}` resolves them for the engine (CORE-API 11, 2026-11-30 player
/// phase 5).
pub fn set_cues(on: bool, pack: Option<&str>, db: f32) -> EngineCommand {
    EngineCommand::SetCues { on, pack: pack.map(str::to_string), db: Some(db) }
}

/// Sign changes of `x`: a tone's pitch, measured without a spectrum (a 1000 Hz word against a 200 Hz guide).
pub fn crossings(x: &[f32]) -> usize {
    x.windows(2).filter(|w| (w[0] <= 0.0) != (w[1] <= 0.0)).count()
}

/// A pad file that is not a WAV (a bad file names itself as a problem, never a panic).
pub fn write_bad_pad(library: &Path, pad_id: &str, key: &str) {
    let dir = library.join("pads").join(pad_id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{key}.wav")), b"not a wav at all").unwrap();
}

/// The pad's settings as `pad.set` resolves them for the engine.
pub fn set_pad(on: bool, pad_id: &str, key: &str, db: f32, fade_ms: u32) -> EngineCommand {
    EngineCommand::SetPad { on, pad_id: Some(pad_id.into()), key: key.into(), db: Some(db), fade_ms }
}

/// The largest jump between two neighbouring samples: a step an on/off fade or a loop point must never make.
pub fn max_step(x: &[f32]) -> f32 {
    x.windows(2).fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs()))
}

/// The RMS of every `frames`-long window of `x`, from `from` to `to`.
pub fn window_rms(x: &[f32], frames: usize, from: usize, to: usize) -> Vec<f32> {
    (from..to.saturating_sub(frames)).step_by(frames).map(|i| rms(&x[i..i + frames])).collect()
}
