//! Spoken cues (CORE-API 11, 2026-11-30 player phase 5): the pack's words mixed into the `guide` bus at
//! `player.cues.db`, and the guide's own duck while a cue says the landing. The control thread reads the pack's WAVs
//! (`<library>/cues/<pack>/<word>.wav`, 48 kHz mono, at most 2 s) and hands them over decoded; here, on the audio
//! thread, one voice per word plays (overlapping words sum), a cancel or the landing fades them out, and the guide
//! curve of the plan is applied to the guide bus BEFORE the words go in, so a duck never eats the very word it makes
//! room for. Nothing here allocates or frees: a replaced pack goes back through the trash ring.
use crate::consts::*;
use crate::core::Stereo;
use crate::msg::CueMsg;
use crate::ramp::Ramp;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use wl_core::cues::{section_slot, CueWordTable, Present, CUE_BACK_MS, SLOTS, WORDS};
use wl_core::transport::{Catalog, RenderPlan};
use wl_core::types::limits::{CUE_DB_DEFAULT, CUE_MAX_DB, CUE_SECONDS};
use wl_core::types::Db;

/// Most words that can sound at once (a word per voice, overlapping words summed).
pub(crate) const MAX_CUE_VOICES: usize = 8;

/// A cue pack, decoded: one mono word per slot of `WORDS`, where the pack has the file. Read and made on the control
/// thread, never here.
pub(crate) struct CuePack {
    words: [Option<Box<[f32]>>; SLOTS],
}

impl CuePack {
    #[inline]
    fn word(&self, slot: usize) -> Option<&[f32]> {
        self.words.get(slot)?.as_deref()
    }
}

/// One word playing: its slot, the pack it is a word of, where it is in the word, and its own gain (a cancel fades it
/// out).
struct Voice {
    word: u8,
    /// Its own pack: another one, or none, while it plays never changes the audio it fades out with.
    pack: Arc<CuePack>,
    pos: usize,
    gain: Ramp,
    done: bool,
}

impl Voice {
    fn new(word: u8, pack: Arc<CuePack>) -> Voice {
        Voice { word, pack, pos: 0, gain: Ramp::at(1.0), done: false }
    }

    /// Fades out over `frames`; one that is silent already is done.
    fn fade_out(&mut self, frames: u32) {
        if !self.gain.ramp_to(0.0, frames) {
            self.done = true;
        }
    }
}

/// The cues on the audio thread (CORE-API 11, 2026-11-30 player phase 5): the pack, the `player.cues` level, the
/// voices, and the guide bus's own gain.
pub(crate) struct Cue {
    /// The level as a gain (the pack's `db`, null = silence).
    gain: Ramp,
    pack: Option<Arc<CuePack>>,
    /// A pack the control thread drops: never freed here.
    trash: Trash,
    voices: [Option<Voice>; MAX_CUE_VOICES],
}

/// Packs waiting for the control thread to drop them.
type Trash = [Option<Arc<CuePack>>; 2];

impl Cue {
    pub(crate) fn new() -> Box<Cue> {
        Box::new(Cue {
            gain: Ramp::at(0.0),
            pack: None,
            trash: [None, None],
            voices: std::array::from_fn(|_| None),
        })
    }

    /// A pack to hand back for dropping, if one waits (the control thread drops it).
    pub(crate) fn take_trash(&mut self) -> Option<Arc<CuePack>> {
        self.trash.iter_mut().find_map(Option::take)
    }

    /// The control thread's settings: the level, and the pack (a new one fades the words that play out).
    pub(crate) fn apply(&mut self, msg: CueMsg) {
        if self.gain.target != msg.gain {
            let frames = if msg.gain < self.gain.value { CUE_DOWN_FRAMES } else { CUE_UP_FRAMES };
            self.gain.set(msg.gain, frames);
        }
        match msg.pack {
            Some(pack) if self.pack.as_ref().is_some_and(|old| Arc::ptr_eq(old, &pack)) => {}
            Some(pack) => {
                self.stop(CUE_BACK_FRAMES);
                if let Some(old) = std::mem::replace(&mut self.pack, Some(pack)) {
                    discard(&mut self.trash, old);
                }
            }
            None => {
                self.stop(CUE_BACK_FRAMES);
                if let Some(old) = self.pack.take() {
                    discard(&mut self.trash, old);
                }
            }
        }
    }

    /// The words fade out over `frames` from where they are (a cancel, a newer press, its landing, another pack).
    fn stop(&mut self, frames: u32) {
        for voice in self.voices.iter_mut().flatten() {
            voice.fade_out(frames);
        }
    }

    /// One block: the guide's own gain first, then the words on top of it (CORE-API 11, 2026-11-30 player phase 5).
    pub(crate) fn render(&mut self, plan: &RenderPlan, guide: &mut Stereo) {
        self.render_guide(plan, guide);
        self.render_words(plan, guide);
    }

    /// The guide's own gain over the block, from the plan's ramps: outside them it plays at full level.
    fn render_guide(&mut self, plan: &RenderPlan, guide: &mut Stereo) {
        if plan.guide.is_empty() {
            return;
        }
        let mut curve = [1.0f32; BLOCK];
        for ramp in plan.guide.iter() {
            let frame = ramp.frame as usize;
            let len = (ramp.len as usize).max(1);
            for i in 0..len {
                let at = frame + i;
                if at >= BLOCK {
                    break;
                }
                let q = ramp.from + (ramp.to - ramp.from) * (i as f32 / len as f32);
                curve[at] = if ramp.power { (q * std::f32::consts::FRAC_PI_2).sin() } else { q };
            }
        }
        for i in 0..BLOCK {
            guide.l[i] *= curve[i];
            guide.r[i] *= curve[i];
        }
    }

    /// The words, summed into the guide bus at the `player.cues` level.
    fn render_words(&mut self, plan: &RenderPlan, guide: &mut Stereo) {
        let Cue { gain, pack, trash, voices } = self;
        let mut next_hit = 0;
        let mut stopped = false;
        for i in 0..BLOCK {
            while next_hit < plan.cues.len() && plan.cues[next_hit].frame as usize <= i {
                if let Some(pack) = pack.as_ref() {
                    let voice = Voice::new(plan.cues[next_hit].word, pack.clone());
                    if let Some(old) = start(voices, voice) {
                        release(trash, pack, old.pack);
                    }
                }
                next_hit += 1;
            }
            if let Some(stop) = plan.cue_stop.filter(|_| !stopped) {
                if stop.frame as usize <= i {
                    for voice in voices.iter_mut().flatten() {
                        voice.fade_out(stop.len);
                    }
                    stopped = true;
                }
            }
            let level = gain.tick();
            let mut l = 0.0f32;
            let mut r = 0.0f32;
            for voice in voices.iter_mut().flatten() {
                let g = voice.gain.tick();
                match voice.pack.word(voice.word as usize).and_then(|word| word.get(voice.pos)) {
                    Some(x) => {
                        voice.pos += 1;
                        l += x * g;
                        r += x * g;
                    }
                    // The pack has no such word, or the word ended.
                    None => voice.done = true,
                }
            }
            if level != 0.0 {
                guide.l[i] += l * level;
                guide.r[i] += r * level;
            }
        }
        for slot in voices.iter_mut() {
            if let Some(voice) = slot.take_if(|v| v.gain.left == 0 && (v.done || v.gain.target == 0.0)) {
                match pack.as_ref() {
                    Some(pack) => release(trash, pack, voice.pack),
                    None => discard(trash, voice.pack),
                }
            }
        }
    }
}

/// Lets go of a voice's pack: the one that plays is held by the cues themselves, so it is never freed here.
fn release(trash: &mut Trash, playing: &Arc<CuePack>, pack: Arc<CuePack>) {
    if !Arc::ptr_eq(playing, &pack) {
        discard(trash, pack);
    }
}

/// A pack for the control thread to drop, once: while it waits there, every other hold on it is let go of here.
fn discard(trash: &mut Trash, pack: Arc<CuePack>) {
    if trash.iter().flatten().any(|t| Arc::ptr_eq(t, &pack)) {
        return;
    }
    match trash.iter_mut().find(|t| t.is_none()) {
        Some(slot) => *slot = Some(pack),
        // The trash ring is full only if the control thread stopped draining: leaking is the one thing left that
        // never frees on the audio thread.
        None => std::mem::forget(pack),
    }
}

/// Starts a word: a free voice, else the one furthest into its word (CORE-API 11, 2026-11-30 player phase 5), which is
/// handed back.
fn start(voices: &mut [Option<Voice>; MAX_CUE_VOICES], voice: Voice) -> Option<Voice> {
    let slot = match voices.iter().position(Option::is_none) {
        Some(free) => free,
        None => (0..MAX_CUE_VOICES)
            .max_by_key(|&i| voices[i].as_ref().map_or(0, |v| v.pos))
            .unwrap_or(0),
    };
    voices[slot].replace(voice)
}

/// The frames a cue's way back and a cancel's fade last (CORE-API 11, 2026-11-30 player phase 5).
const CUE_BACK_FRAMES: u32 = (CUE_BACK_MS as u64 * RATE as u64 / 1000) as u32;

/// What the control thread's cues last told the audio thread, so a message goes only when something changed.
#[derive(Clone, Copy, PartialEq)]
struct Sent {
    gain: f32,
    pack: u64,
    words: u64,
}

/// The control thread's cues (CORE-API 11, 2026-11-30 player phase 5): the settings, the pack's WAVs decoded, and the
/// word every section speaks. Every file is read here, never on the audio thread; the table is rebuilt when the pack
/// or the catalog changes and swapped in beside it, like the catalogs.
pub(crate) struct CueLoader {
    /// `<library>/cues`.
    dir: PathBuf,
    on: bool,
    /// The pack's folder name under `<library>/cues/`.
    pack: Option<String>,
    db: Db,
    /// The words of the pack that is loaded, and its name.
    present: Present,
    loaded: Option<(String, Arc<CuePack>)>,
    /// The word table for the catalog in use, and the pack it was made for.
    words: Option<Arc<CueWordTable>>,
    /// The word each song and section speaks, for the alerts a missing one raises: it is named once per pack and word.
    warned: std::collections::BTreeSet<String>,
    /// The pack that did not load, and why; it is named once per pack.
    problem: Option<(String, String)>,
    sent: Option<Sent>,
}

impl CueLoader {
    pub(crate) fn new(library: &Path) -> CueLoader {
        CueLoader {
            dir: library.join("cues"),
            on: false,
            pack: None,
            db: Some(CUE_DB_DEFAULT),
            present: [false; SLOTS],
            loaded: None,
            words: None,
            warned: std::collections::BTreeSet::new(),
            problem: None,
            sent: None,
        }
    }

    /// `settings.player.cues`: on, the pack's folder name and its level (CORE-API 11, 2026-11-30 player phase 5).
    pub(crate) fn set(&mut self, on: bool, pack: Option<String>, db: Db) {
        if self.pack != pack {
            self.warned.clear();
            self.problem = None;
        }
        self.on = on;
        self.pack = pack;
        self.db = db;
    }

    /// Another library folder: the packs moved with it, so what it has decoded is not of use.
    pub(crate) fn set_library(&mut self, library: &Path) {
        self.dir = library.join("cues");
        self.loaded = None;
        self.present = [false; SLOTS];
        self.warned.clear();
        self.problem = None;
    }

    /// The level as a gain, and the pack that plays (CORE-API 11, 2026-11-30 player phase 5).
    fn gain(&self) -> f32 {
        match self.db {
            Some(db) if self.on => db_to_gain(db.min(CUE_MAX_DB)),
            _ => 0.0,
        }
    }

    /// Reads the pack when it changed and makes its words table for `catalog`, as the catalogs are made: the olds are
    /// named once, and the table is kept for the next catalog swap.
    pub(crate) fn refresh(&mut self, catalog: &Catalog) -> (Option<CueMsg>, Vec<String>) {
        let mut alerts = Vec::new();
        let wanted = self.pack.clone().filter(|_| self.on);
        match wanted {
            Some(name) => {
                let loaded = self.loaded.as_ref().is_some_and(|(old, _)| *old == name);
                if !loaded {
                    match self.load(&name, &mut alerts) {
                        Ok((present, pack)) => {
                            self.present = present;
                            self.loaded = Some((name.clone(), pack));
                            self.problem = None;
                        }
                        Err(problem) => {
                            self.present = [false; SLOTS];
                            self.loaded = None;
                            if self.problem.as_ref() != Some(&(name.clone(), problem.clone())) {
                                alerts.push(problem.clone());
                                self.problem = Some((name.clone(), problem));
                            }
                        }
                    }
                }
            }
            None => {
                self.present = [false; SLOTS];
                self.loaded = None;
                self.problem = None;
            }
        }
        // Every word a song needs takes a slot; one the loaded pack has not is named once per pack and the word it
        // wanted. A pack that did not load has said so already: one alert, and no word of it is named (CORE-API 11,
        // 2026-11-30 player phase 5).
        for song in catalog.songs.iter().filter(|_| self.loaded.is_some()) {
            for section in &song.song.sections {
                if section_slot(section.kind, &section.label, &self.present).is_none() {
                    let word = WORDS[section.kind.midi_code() as usize];
                    let key = format!("{}/{word}", self.pack.as_deref().unwrap_or_default());
                    if self.warned.insert(key) {
                        alerts.push(format!(
                            "cue pack {:?} has no word {word:?}: the {} of {} says nothing",
                            self.pack.as_deref().unwrap_or_default(),
                            section.id,
                            song.song.title
                        ));
                    }
                }
            }
        }
        self.words = self.loaded.as_ref().map(|_| Arc::new(CueWordTable::new(catalog, &self.present)));
        (self.message(), alerts)
    }

    /// The message the audio thread needs now, if anything changed since the last one.
    pub(crate) fn message(&mut self) -> Option<CueMsg> {
        let gain = self.gain();
        let (pack, words) = match self.words.as_ref() {
            Some(words) => (self.loaded.as_ref().map(|(_, pack)| pack.clone()), Some(words.clone())),
            None => (None, None),
        };
        let pack_id = pack.as_ref().map_or(0, |p| Arc::as_ptr(p) as u64);
        let words_id = words.as_ref().map_or(0, |w| Arc::as_ptr(w) as u64);
        let sent = Sent { gain, pack: pack_id, words: words_id };
        if self.sent == Some(sent) {
            return None;
        }
        self.sent = Some(sent);
        Some(CueMsg { gain, pack, words })
    }

    /// Decodes one pack (CORE-API 11, 2026-11-30 player phase 5): 48 kHz mono, at most 2 s per word. A word that is
    /// missing is simply absent; one that cannot be read is absent too and says so once (the alerts of `refresh`).
    fn load(&mut self, name: &str, alerts: &mut Vec<String>) -> Result<(Present, Arc<CuePack>), String> {
        let dir = self.dir.join(name);
        if !dir.is_dir() {
            return Err(format!("cue pack {} is not a folder under cues/: cues are off", dir.display()));
        }
        let mut present = [false; SLOTS];
        let mut words: [Option<Box<[f32]>>; SLOTS] = Default::default();
        let mut any = false;
        for (slot, word) in WORDS.iter().enumerate() {
            let path = dir.join(format!("{word}.wav"));
            if !path.is_file() {
                continue;
            }
            match read_word(&path) {
                Ok(data) => {
                    present[slot] = true;
                    words[slot] = Some(data);
                    any = true;
                }
                Err(problem) => {
                    if self.warned.insert(format!("{name}/{word}")) {
                        alerts.push(problem);
                    }
                }
            }
        }
        if !any {
            return Err(format!("cue pack {} has no word cues can play: cues are off", dir.display()));
        }
        Ok((present, Arc::new(CuePack { words })))
    }
}

/// Reads one word's WAV: 48 kHz mono, at most `CUE_SECONDS` long, every sample a finite number (any other would reach
/// the guide bus and every mix: refused, as in a pad file).
fn read_word(path: &Path) -> Result<Box<[f32]>, String> {
    let what = path.display();
    let mut wav = hound::WavReader::open(path).map_err(|e| format!("cue word {what} cannot be read: {e}"))?;
    let spec = wav.spec();
    if spec.sample_rate != RATE {
        return Err(format!("cue word {what} is {} Hz, not 48000", spec.sample_rate));
    }
    if spec.channels != 1 {
        return Err(format!("cue word {what} has {} channels, not 1", spec.channels));
    }
    let frames = wav.duration() as usize;
    if frames as f64 / RATE as f64 > f64::from(*CUE_SECONDS.end()) {
        return Err(format!("cue word {what} is longer than {} s", CUE_SECONDS.end()));
    }
    let mut data = vec![0.0f32; frames].into_boxed_slice();
    let scale = |bits: u16| 1.0 / (1u64 << (bits.clamp(8, 32) - 1)) as f32;
    match spec.sample_format {
        hound::SampleFormat::Float => {
            for (i, s) in wav.samples::<f32>().enumerate() {
                match s {
                    Ok(v) if !v.is_finite() => return Err(format!("cue word {what}: a sample is not a finite number")),
                    Ok(v) => data[i.min(frames.saturating_sub(1))] = v,
                    Err(e) => return Err(format!("cue word {what} failed while reading: {e}")),
                }
            }
        }
        hound::SampleFormat::Int => {
            let k = scale(spec.bits_per_sample);
            for (i, s) in wav.samples::<i32>().enumerate() {
                match s {
                    Ok(v) => data[i.min(frames.saturating_sub(1))] = v as f32 * k,
                    Err(e) => return Err(format!("cue word {what} failed while reading: {e}")),
                }
            }
        }
    }
    Ok(data)
}
