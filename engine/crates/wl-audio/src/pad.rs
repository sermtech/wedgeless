//! The pad (CORE-API 11, 2026-11-30): an ambient sound in the playing song's key that the band hears under
//! everything. A thread of its own decodes the WAVs (one per key, `<library>/pads/<pad_id>/<key>.wav`) for the key
//! that plays and the likely next one, and the control thread hands them over; here, on the audio thread, up to two
//! voices crossfade (equal power), the file loops with a 2 s equal-power overlap, and the level and the on/off fade
//! ramp. Nothing here allocates or frees: a replaced buffer goes back through the trash ring. The pad plays into the
//! `pads` group's ears and its house buffer, before the group's house level and mute (core.rs).
use crate::consts::*;
use crate::core::Stereo;
use crate::msg::{PadMsg, PadVoiceMsg};
use crate::ramp::Ramp;
use std::f32::consts::FRAC_PI_2;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::Duration;
use wl_core::pad::{key_name, FOLLOW};
use wl_core::types::limits::{PAD_DB_DEFAULT, PAD_FADE_DEFAULT_MS, PAD_SECONDS};
use wl_core::types::Db;

/// How many pad files the loader opened, for the test that a key it could not read is not read again.
#[cfg(test)]
static OPENS: AtomicUsize = AtomicUsize::new(0);

/// The pad's WAV, decoded: interleaved stereo frames (a mono file's one sample is both sides).
pub(crate) struct PadBuf {
    frames: usize,
    data: Box<[f32]>,
}

impl PadBuf {
    #[inline]
    fn frame(&self, i: usize) -> (f32, f32) {
        (self.data[2 * i], self.data[2 * i + 1])
    }
}

/// One voice: a WAV, where it is in the loop, and its place in the equal-power crossfade (`mix` 0..1, its gain
/// sin(mix pi/2): two voices whose `mix` adds to 1 hold their power exactly).
struct Voice {
    id: u64,
    buf: Box<PadBuf>,
    pos: usize,
    /// Frames of one loop: the file minus its 2 s overlap.
    play: usize,
    /// Frames of the file's tail that crossfade into its head (a file shorter than two overlaps has fewer).
    overlap: usize,
    mix: Ramp,
}

impl Voice {
    fn new(id: u64, buf: Box<PadBuf>, mix: f32, frames: u32) -> Voice {
        let n = buf.frames;
        let overlap = PAD_LOOP_OVERLAP.min(n / 2);
        let mut mix = Ramp::at(mix);
        mix.ramp_to(1.0, frames);
        Voice { id, buf, pos: 0, play: n - overlap, overlap, mix }
    }

    /// The gain it plays at, moving one frame along its crossfade: sin of its progress (0 = silent, 1 = alone).
    #[inline]
    fn gain(&mut self) -> f32 {
        (self.mix.tick().clamp(0.0, 1.0) * FRAC_PI_2).sin()
    }

    /// One frame of the loop: the file's first 2 s crossfade with its last 2 s at equal power, so the loop point has
    /// neither a step nor a dip (CORE-API 11, 2026-11-30).
    #[inline]
    fn read(&mut self) -> (f32, f32) {
        let p = self.pos;
        let (l, r) = if p < self.overlap {
            let (s, c) = ((p as f32 / self.overlap as f32) * FRAC_PI_2).sin_cos();
            let (hl, hr) = self.buf.frame(p);
            let (tl, tr) = self.buf.frame(self.play + p);
            (hl * s + tl * c, hr * s + tr * c)
        } else {
            self.buf.frame(p)
        };
        self.pos = if p + 1 >= self.play { 0 } else { p + 1 };
        (l, r)
    }
}

/// The pad on the audio thread (CORE-API 11, 2026-11-30): its settings, its level and on/off ramps, and its voices.
pub(crate) struct Pad {
    on: bool,
    /// The `pads` group, when the library has one: its ears and its house buffer take the pad.
    group: Option<u8>,
    level: Ramp,
    /// The on/off fade (0..1), over `fade_frames`.
    master: Ramp,
    fade_frames: u32,
    voices: [Option<Voice>; 2],
    /// Buffers waiting for the control thread to drop them: never freed here.
    trash: [Option<Box<PadBuf>>; 2],
    /// The voice the control thread has playing (0 = none).
    id: u64,
}

impl Pad {
    pub(crate) fn new() -> Box<Pad> {
        Box::new(Pad {
            on: false,
            group: None,
            level: Ramp::at(0.0),
            master: Ramp::at(0.0),
            fade_frames: 1,
            voices: [None, None],
            trash: [None, None],
            id: 0,
        })
    }

    /// The group the pad plays into, if the library has the `pads` group.
    pub(crate) fn group(&self) -> Option<u8> {
        self.group
    }

    /// Nothing to add to a block: off, faded out, with no voice left.
    pub(crate) fn silent(&self) -> bool {
        !self.on && self.master.value == 0.0 && self.master.left == 0 && self.voices.iter().all(Option::is_none)
    }

    /// A buffer to hand back for dropping, if one waits (the control thread drops it).
    pub(crate) fn take_trash(&mut self) -> Option<Box<PadBuf>> {
        self.trash.iter_mut().find_map(Option::take)
    }

    fn discard(&mut self, buf: Box<PadBuf>) {
        match self.trash.iter_mut().find(|t| t.is_none()) {
            Some(slot) => *slot = Some(buf),
            // The trash ring is full only if the control thread stopped draining: leaking is the one thing left that
            // never frees on the audio thread.
            None => std::mem::forget(buf),
        }
    }

    /// A new set of settings and, when it changed, the voice to play. A level change never restarts the loop.
    pub(crate) fn apply(&mut self, msg: PadMsg) {
        self.group = msg.group;
        self.fade_frames = msg.fade_frames.max(1);
        if self.level.target != msg.gain {
            let frames = if msg.gain < self.level.value { PAD_DOWN_FRAMES } else { PAD_UP_FRAMES };
            self.level.set(msg.gain, frames);
        }
        if self.on != msg.on {
            self.on = msg.on;
            if msg.on && self.voices.iter().any(Option::is_some) {
                self.on_again();
            } else {
                self.master.set(if msg.on { 1.0 } else { 0.0 }, self.fade_frames);
            }
        }
        match msg.voice {
            PadVoiceMsg::Keep => {}
            PadVoiceMsg::Silent => {
                self.id = 0;
                for v in self.voices.iter_mut().flatten() {
                    v.mix.ramp_to(0.0, self.fade_frames);
                }
            }
            PadVoiceMsg::Play { id, buf } => {
                if self.voices.iter().flatten().any(|v| v.id == id) {
                    // The same voice as the one that plays.
                    self.discard(buf);
                } else {
                    self.id = id;
                    self.start_voice(id, buf);
                }
            }
        }
        // A voice that faded out is done with: back to the control thread.
        for i in 0..2 {
            let done = self.voices[i].as_ref().is_some_and(|v| v.mix.value == 0.0 && v.mix.target == 0.0 && v.mix.left == 0);
            if done {
                if let Some(old) = self.voices[i].take() {
                    self.discard(old.buf);
                }
            }
        }
    }

    /// On again inside the off-fade: each voice takes over the gain that fade left it and goes on from there, up when it
    /// is the one that plays, and only ever down when it is on its way out.
    fn on_again(&mut self) {
        for v in self.voices.iter_mut().flatten() {
            let gain = (v.mix.value.clamp(0.0, 1.0) * FRAC_PI_2).sin() * self.master.value;
            v.mix.value = gain.clamp(0.0, 1.0).asin() / FRAC_PI_2;
            v.mix.ramp_to(v.mix.target, self.fade_frames);
        }
        self.master = Ramp::at(1.0);
    }

    /// Puts a new voice in a free slot, starting at 0 while the playing one goes to 0 over the same fade (their
    /// progress always adds to 1, so the pair holds its power). With both slots busy, the quieter one makes room and
    /// the new voice takes up its progress, so a second change of key mid-crossfade keeps the power too.
    fn start_voice(&mut self, id: u64, buf: Box<PadBuf>) {
        let (slot, from) = match self.voices.iter().position(Option::is_none) {
            Some(free) => (free, 0.0),
            None => {
                let quietest = (0..2)
                    .min_by(|&a, &b| {
                        let m = |i: usize| self.voices[i].as_ref().map_or(0.0, |v| v.mix.value);
                        m(a).total_cmp(&m(b))
                    })
                    .expect("two voices");
                let from = self.voices[quietest].as_ref().map_or(0.0, |v| v.mix.value);
                if let Some(old) = self.voices[quietest].take() {
                    self.discard(old.buf);
                }
                (quietest, from)
            }
        };
        for (i, v) in self.voices.iter_mut().enumerate() {
            if let Some(v) = v.as_mut().filter(|_| i != slot) {
                v.mix.ramp_to(0.0, self.fade_frames);
            }
        }
        self.voices[slot] = Some(Voice::new(id, buf, from, self.fade_frames));
    }

    /// One block of the pad into the `pads` group's ears and its house buffer (before the group's house level and
    /// mute, which `group_levels` applies).
    pub(crate) fn render(&mut self, ear: &mut Stereo, house: &mut Stereo) {
        for i in 0..BLOCK {
            let k = self.level.tick() * self.master.tick();
            let (mut l, mut r) = (0.0f32, 0.0f32);
            for v in self.voices.iter_mut().flatten() {
                let g = v.gain();
                let (a, b) = v.read();
                l += a * g;
                r += b * g;
            }
            ear.l[i] += l * k;
            ear.r[i] += r * k;
            house.l[i] += l * k;
            house.r[i] += r * k;
        }
        // Off, faded out: nothing of the pad is rendered again, and its buffers go back to the control thread.
        if !self.on && self.master.left == 0 && self.master.value == 0.0 {
            for i in 0..2 {
                if let Some(v) = self.voices[i].take() {
                    self.discard(v.buf);
                }
            }
        }
    }
}

/// The `pads` group of library.json: the pad plays in it (CORE-API 11, 2026-11-30).
pub(crate) const PAD_GROUP: &str = "pads";

/// What the control thread's pad last told the audio thread, so a message goes only when something changed.
#[derive(Clone, Copy, PartialEq)]
struct Sent {
    on: bool,
    db: Db,
    fade_ms: u32,
    id: u64,
    group: Option<u8>,
}

/// One pad file to decode, and the `set` it was asked for at.
#[derive(Clone)]
struct Job {
    /// `<library>/pads`.
    dir: PathBuf,
    pad_id: String,
    key: String,
    asked: u64,
}

type Decoded = (Job, Result<Box<PadBuf>, String>);

/// The control thread's pad (CORE-API 11, 2026-11-30): the settings of `pad.set`, the key the follow resolves to, the
/// WAVs it keeps decoded (the one that plays and the one the next song needs) and the message it hands the audio
/// thread. Every file is read on the loader's own thread, one at a time: up to 120 s of audio never holds up the
/// control thread's commands, nor the audio thread.
pub(crate) struct PadLoader {
    /// `<library>/pads`.
    dir: PathBuf,
    jobs: Sender<Job>,
    decoded: Receiver<Decoded>,
    /// The file being decoded, if one is, and the one `wait` took off the channel.
    loading: Option<Job>,
    arrived: Option<Decoded>,
    /// How many `set`s there were: a file that failed before the last one is read again.
    asked: u64,
    on: bool,
    pad_id: Option<String>,
    /// A key name or `"follow"`.
    key: String,
    db: Db,
    fade_ms: u32,
    /// The key that plays now.
    now_key: Option<String>,
    /// Why follow has no key to give, and why the file does not play.
    follow_problem: Option<String>,
    file_problem: Option<String>,
    /// The voice the audio thread plays: its id and the (sound, key) it is.
    playing: Option<(u64, String, String)>,
    /// The (sound, key) it was last told to play, which an off-fade may still hold; None once told to fade it out.
    on_air: Option<(String, String)>,
    /// No voice has been handed over since the pad was last off.
    was_off: bool,
    /// The voice loaded for the likely next key, waiting for the follow to reach it.
    ready: Option<(u64, String, String, Box<PadBuf>)>,
    /// A (sound, key) that did not load: it is not read again until the next `pad.set`.
    failed: Option<(String, String)>,
    /// The (sound, key) the next song needs that did not load: not read again until the next `pad.set`, the pad
    /// folder, or another key.
    warm_failed: Option<(String, String)>,
    /// The voice to hand over with the next message.
    pending: Option<(u64, Option<Box<PadBuf>>)>,
    next_id: u64,
    sent: Option<Sent>,
}

impl PadLoader {
    pub(crate) fn new(library: &Path) -> std::io::Result<PadLoader> {
        let (jobs, todo) = std::sync::mpsc::channel::<Job>();
        let (done, decoded) = std::sync::mpsc::channel();
        // It ends when the loader, and with it `jobs`, is dropped.
        std::thread::Builder::new().name("wl-pad".into()).spawn(move || {
            while let Ok(job) = todo.recv() {
                let read = load(&job.dir, &job.pad_id, &job.key);
                if done.send((job, read)).is_err() {
                    break;
                }
            }
        })?;
        Ok(PadLoader {
            dir: library.join("pads"),
            jobs,
            decoded,
            loading: None,
            arrived: None,
            asked: 0,
            on: false,
            pad_id: None,
            key: FOLLOW.to_string(),
            db: Some(PAD_DB_DEFAULT),
            fade_ms: PAD_FADE_DEFAULT_MS,
            now_key: None,
            follow_problem: None,
            file_problem: None,
            playing: None,
            on_air: None,
            was_off: true,
            ready: None,
            failed: None,
            warm_failed: None,
            pending: None,
            next_id: 1,
            sent: None,
        })
    }

    /// A file is being decoded.
    pub(crate) fn loading(&self) -> bool {
        self.loading.is_some()
    }

    /// Waits until the file being decoded is there (or `timeout`): the next `follow` takes it.
    pub(crate) fn wait(&mut self, timeout: Duration) {
        if self.arrived.is_none() {
            self.arrived = self.decoded.recv_timeout(timeout).ok();
        }
    }

    /// `pad.set` resolved by the server: an absent field stays as it is. A file that failed is read again, because
    /// the desk may have just put it there.
    pub(crate) fn set(&mut self, on: Option<bool>, pad_id: Option<String>, key: Option<String>, db: Option<Db>, fade_ms: Option<u32>) {
        if let Some(on) = on {
            self.on = on;
        }
        if let Some(id) = pad_id.filter(|id| self.pad_id.as_deref() != Some(id.as_str())) {
            // Another sound: nothing loaded for the old one is of use.
            self.pad_id = Some(id);
            self.playing = None;
            self.ready = None;
        }
        if let Some(key) = key {
            self.key = key;
        }
        if let Some(db) = db {
            self.db = db;
        }
        if let Some(ms) = fade_ms {
            self.fade_ms = ms;
        }
        self.failed = None;
        self.warm_failed = None;
        self.asked += 1;
    }

    /// Another library folder: the pad's folder moved with it, so what it has decoded is not of use.
    pub(crate) fn set_library(&mut self, library: &Path) {
        self.dir = library.join("pads");
        self.playing = None;
        self.ready = None;
        self.failed = None;
        self.warm_failed = None;
    }

    /// The key that plays now and why it does not (CORE-API 11, 2026-11-30), for the state push.
    pub(crate) fn face(&self) -> (Option<String>, Option<String>) {
        (self.now_key.clone(), self.file_problem.clone().or_else(|| self.follow_problem.clone()))
    }

    /// Follows the songs: `song_key` is the key text of the playing song (else the ready one), `next_key` the one the
    /// next item names. Resolves the key that plays, asks for the file it needs and then for the next one.
    pub(crate) fn follow(&mut self, song_key: Option<&str>, next_key: Option<&str>) {
        match key_name(&self.key) {
            // A key of its own, whatever plays.
            Some(key) => {
                self.now_key = Some(key.to_string());
                self.follow_problem = None;
            }
            None => match song_key.and_then(key_name) {
                Some(key) => {
                    self.now_key = Some(key.to_string());
                    self.follow_problem = None;
                }
                // A song without a key keeps the last one, and says so (CORE-API 11, 2026-11-30).
                None => {
                    self.follow_problem = Some(match &self.now_key {
                        Some(key) => format!("the song has no key: the pad keeps {key}"),
                        None => "no song is playing or ready with a key: the pad has nothing to follow".to_string(),
                    });
                }
            },
        }
        self.voices(key_name(next_key.unwrap_or_default()).map(str::to_string));
    }

    /// Hands over the file that plays now (asking for it when it is not the one loaded) and keeps the next one ready.
    fn voices(&mut self, next: Option<String>) {
        let arrived = self.arrived();
        let (Some(pad_id), Some(key)) = (self.pad_id.clone(), self.now_key.clone()) else {
            // No sound chosen, or nothing to follow: the voice that plays fades out.
            if self.playing.take().is_some() {
                self.silence();
            }
            self.ready = None;
            return;
        };
        if !self.on {
            // Off: the audio thread ramps its voices out and gives their buffers back when the fade ends, so nothing
            // is kept decoded here and no file is read until the pad is turned on again (CORE-API 11, 2026-11-30).
            self.playing = None;
            self.ready = None;
            self.was_off = true;
            return;
        }
        let wanted = (pad_id.clone(), key.clone());
        let next = next.filter(|n| *n != key).map(|n| (pad_id, n));
        if let Some((job, read)) = arrived {
            self.take(job, read, &wanted, next.as_ref());
        }
        let playing = self.playing.as_ref().map(|(_, p, k)| (p.clone(), k.clone()));
        if playing.as_ref() != Some(&wanted) && self.failed.as_ref() != Some(&wanted) {
            // The file the next song needs is often the one that plays next: it is already decoded.
            match self.ready.take_if(|(_, p, k, _)| (&*p, &*k) == (&wanted.0, &wanted.1)) {
                Some((id, _, _, buf)) => self.play(id, wanted, buf),
                None => {
                    // On again inside the off-fade with another key: the old one is not brought up until the new one's
                    // file is there.
                    if self.was_off && self.on_air.as_ref().is_some_and(|old| *old != wanted) {
                        self.silence();
                    }
                    self.ask(wanted);
                }
            }
        }
        // The next song's key, decoded while this one plays (a file that is not there is not a problem yet).
        if self.ready.as_ref().map(|(_, p, k, _)| (p, k)) != next.as_ref().map(|(p, k)| (p, k)) {
            self.ready = None;
            if let Some(next) = next.filter(|n| self.warm_failed.as_ref() != Some(n)) {
                self.ask(next);
            }
        }
    }

    /// The file that was decoded since the last tick, if one was.
    fn arrived(&mut self) -> Option<Decoded> {
        let arrived = match self.arrived.take() {
            Some(decoded) => Some(decoded),
            None => match self.decoded.try_recv() {
                Ok(decoded) => Some(decoded),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    self.loading.take().map(|job| (job, Err("the pad's file reader stopped".to_string())))
                }
            },
        };
        if arrived.is_some() {
            self.loading = None;
        }
        arrived
    }

    /// Asks for a file. One is decoded at a time: while one is, the next tick asks again for what is still needed.
    fn ask(&mut self, (pad_id, key): (String, String)) {
        if self.loading.is_some() {
            return;
        }
        let job = Job { dir: self.dir.clone(), pad_id, key, asked: self.asked };
        // A reader that stopped shows as the job's failure (`arrived`).
        let _ = self.jobs.send(job.clone());
        self.loading = Some(job);
    }

    /// A decoded file: the one to play, the next song's, or one nothing needs any more.
    fn take(&mut self, job: Job, read: Result<Box<PadBuf>, String>, wanted: &(String, String), next: Option<&(String, String)>) {
        if job.dir != self.dir {
            return;
        }
        let what = (job.pad_id, job.key);
        match read {
            Ok(buf) => {
                let id = self.next_id;
                self.next_id += 1;
                if what == *wanted {
                    self.failed = None;
                    self.play(id, what, buf);
                } else if next == Some(&what) {
                    self.ready = Some((id, what.0, what.1, buf));
                }
            }
            // It failed before the last `pad.set`: it is read again, because the desk may have just put it there.
            Err(_) if job.asked != self.asked => {}
            Err(problem) if what == *wanted => {
                self.playing = None;
                self.silence();
                self.file_problem = Some(problem);
                self.failed = Some(what);
            }
            // One failed read is enough until the desk changes something: a pad folder may miss a key, and every follow
            // tick must not open it again (CORE-API 11, 2026-11-30).
            Err(_) => {
                if next == Some(&what) {
                    self.warm_failed = Some(what);
                }
            }
        }
    }

    /// The voices the audio thread has fade out.
    fn silence(&mut self) {
        self.pending = Some((0, None));
        self.on_air = None;
    }

    /// This voice plays from now on.
    fn play(&mut self, id: u64, (pad_id, key): (String, String), buf: Box<PadBuf>) {
        self.on_air = Some((pad_id.clone(), key.clone()));
        self.was_off = false;
        self.playing = Some((id, pad_id, key));
        self.pending = Some((id, Some(buf)));
        self.file_problem = None;
    }

    /// The message the audio thread needs now, if anything changed since the last one.
    pub(crate) fn message(&mut self, group: Option<u8>) -> Option<PadMsg> {
        let (id, voice) = match self.pending.take() {
            Some((0, _)) | Some((_, None)) => (0, PadVoiceMsg::Silent),
            Some((id, Some(buf))) => (id, PadVoiceMsg::Play { id, buf }),
            None => (self.playing.as_ref().map_or(0, |(id, _, _)| *id), PadVoiceMsg::Keep),
        };
        let sent = Sent { on: self.on, db: self.db, fade_ms: self.fade_ms, id, group };
        if matches!(voice, PadVoiceMsg::Keep) && self.sent == Some(sent) {
            return None;
        }
        self.sent = Some(sent);
        let gain = self.db.filter(|d| d.is_finite()).map_or(0.0, |d| db_to_gain(d.min(0.0)));
        let fade_frames = (u64::from(self.fade_ms) * RATE as u64 / 1000) as u32;
        Some(PadMsg { on: self.on, group, gain, fade_frames, voice })
    }
}

/// Decodes one key's WAV (CORE-API 11, 2026-11-30: 48 kHz, mono or stereo, float or 24-bit / 16-bit int, 6 to
/// 120 s); a file that is missing or anything else is the text that names it.
fn load(dir: &Path, pad_id: &str, key: &str) -> Result<Box<PadBuf>, String> {
    #[cfg(test)]
    OPENS.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(pad_id).join(format!("{key}.wav"));
    let what = path.display();
    let mut wav = hound::WavReader::open(&path).map_err(|e| format!("pad file {what} cannot be read: {e}"))?;
    let spec = wav.spec();
    if spec.sample_rate != RATE {
        return Err(format!("pad file {what} is {} Hz, not 48000", spec.sample_rate));
    }
    if spec.channels != 1 && spec.channels != 2 {
        return Err(format!("pad file {what} has {} channels, not 1 or 2", spec.channels));
    }
    let channels = spec.channels as usize;
    let frames = wav.duration() as usize;
    let seconds = frames as f64 / RATE as f64;
    if seconds < f64::from(*PAD_SECONDS.start()) || seconds > f64::from(*PAD_SECONDS.end()) {
        let (lo, hi) = (PAD_SECONDS.start(), PAD_SECONDS.end());
        return Err(format!("pad file {what} is {seconds:.1} s, not {lo} to {hi} s"));
    }
    let mut data = vec![0.0f32; frames * 2].into_boxed_slice();
    let read = match spec.sample_format {
        hound::SampleFormat::Float => decode::<f32>(&mut wav, frames, channels, |v| v, &mut data),
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample.clamp(8, 32) - 1)) as f32;
            decode::<i32>(&mut wav, frames, channels, |v| v as f32 * scale, &mut data)
        }
    };
    match read {
        Ok(()) => Ok(Box::new(PadBuf { frames, data })),
        Err(e) => Err(format!("pad file {what} failed while reading: {e}")),
    }
}

/// Reads every frame of a WAV into interleaved stereo `data` (a mono file's sample is both sides), `conv`erted; a float
/// file that holds a sample that is not a finite number would reach every mix, so it is an error.
fn decode<S: hound::Sample + Copy>(
    wav: &mut hound::WavReader<std::io::BufReader<std::fs::File>>,
    frames: usize,
    channels: usize,
    conv: impl Fn(S) -> f32,
    data: &mut [f32],
) -> Result<(), String> {
    let mut it = wav.samples::<S>();
    for i in 0..frames {
        let mut side = [0.0f32; 2];
        for s in 0..channels {
            match it.next() {
                Some(Ok(v)) => side[s] = Some(conv(v)).filter(|x| x.is_finite()).ok_or("a sample is not a finite number")?,
                Some(Err(e)) => return Err(e.to_string()),
                None => return Err("the file ends before its header says".to_string()),
            }
        }
        if channels == 1 {
            side[1] = side[0];
        }
        data[2 * i] = side[0];
        data[2 * i + 1] = side[1];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small pad buffer: `frames` frames of a constant, enough for a voice to read.
    fn buf(frames: usize) -> Box<PadBuf> {
        Box::new(PadBuf { frames, data: vec![0.25f32; frames * 2].into_boxed_slice() })
    }

    fn msg(on: bool, voice: PadVoiceMsg, fade_frames: u32) -> PadMsg {
        PadMsg { on, group: Some(0), gain: 1.0, fade_frames, voice }
    }

    /// A 6 s mono WAV, the shortest the contract takes, so a key that has one loads.
    fn write_wav(path: &Path) {
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("the pad's folder");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: RATE,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut wav = hound::WavWriter::create(path, spec).expect("a pad file");
        for _ in 0..RATE as u32 * 6 {
            wav.write_sample(0.0f32).expect("a sample");
        }
        wav.finalize().expect("a finished file");
    }

    #[test]
    fn a_key_whose_file_failed_is_not_read_again() {
        // The contract lets a pad folder miss keys, and the next song's key is decoded while the song before it plays:
        // a folder without that key must cost one failed open, not one per follow tick (the control thread reads and
        // formats the error there).
        let dir = std::env::temp_dir().join(format!("wl-pad-warm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_wav(&dir.join("pads").join("warm").join("C.wav"));
        let mut pad = PadLoader::new(&dir).expect("the pad's thread");
        pad.set(Some(true), Some("warm".into()), Some("follow".into()), Some(Some(PAD_DB_DEFAULT)), Some(500));
        let opens = || OPENS.load(Ordering::Relaxed);
        let base = opens();
        // Every file it asked for is read.
        let settle = |pad: &mut PadLoader| {
            pad.follow(Some("C"), Some("D"));
            while pad.loading() {
                pad.wait(Duration::from_secs(10));
                pad.follow(Some("C"), Some("D"));
            }
        };
        settle(&mut pad);
        assert_eq!(opens() - base, 2, "the key that plays and the next one, once each");
        for _ in 0..50 {
            settle(&mut pad);
            let _ = pad.message(Some(0));
        }
        assert_eq!(opens() - base, 2, "D has no file: it is not opened again");
        // A pad.set tries again, because the desk may have just put the file there.
        pad.set(None, None, Some("follow".into()), None, None);
        settle(&mut pad);
        assert_eq!(opens() - base, 3, "a new pad.set reads D again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_off_pad_stops_rendering_its_voices_and_gives_their_buffers_back() {
        let mut pad = Pad::new();
        pad.apply(msg(true, PadVoiceMsg::Play { id: 1, buf: buf(256) }, 480));
        let (mut ear, mut house) = (Stereo::ZERO, Stereo::ZERO);
        for _ in 0..8 {
            pad.render(&mut ear, &mut house);
        }
        assert!(!pad.silent(), "the pad plays");
        pad.apply(msg(false, PadVoiceMsg::Keep, 480));
        for _ in 0..8 {
            pad.render(&mut ear, &mut house);
        }
        assert!(pad.silent(), "the off fade ended: the pad renders nothing");
        assert!(pad.take_trash().is_some(), "the voice's buffer went back to the control thread");
    }
}
