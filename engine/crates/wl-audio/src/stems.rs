//! Song stems streamed from disk (SONG-PACKAGE 1, 4). A reader thread decodes stem files and writes fixed pages of
//! frames into a shared page pool; a page holds the stems' own channels, raw: their level, pan and mute are the audio
//! thread's (CORE-API 11, 2026-11-30). The stems past a page's 64 channels are premixed into one stereo rest bus per
//! target, at their saved level, pan and mute, as every stem used to be. The audio thread copies frames out of the pool
//! and never waits: a page that is not there yet plays as silence (an underrun).
//!
//! What the reader keeps loaded, most urgent first: 1 s ahead of every playhead the audio thread publishes; the first
//! second of the next setlist item from that item's own start; the section starts (and the song start) of the playing
//! song, nearest after its playhead first; then the section starts of the next song and of the other songs the
//! transport may play. A page of a more urgent class evicts a loaded page of a less urgent one, never one a playhead
//! reads ahead of, so a full pool never starves what is playing. Pages are reused through a seqlock, so a page being
//! rewritten is never read.
use crate::consts::RATE;
use crate::event::EngineEvent;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::broadcast;
use wl_core::types::{Alert, AlertLevel};

/// Frames of a page of a narrow song (42.7 ms).
pub(crate) const PAGE_FRAMES: usize = 2048;
/// Channels per frame at most: the stems a page holds one by one (CORE-API 11, 2026-11-30).
pub(crate) const MAX_WIDTH: usize = 64;
/// Samples a slot holds (2048 frames x 24 channels), the same for every song: a wider song's page holds fewer frames
/// (a 2 channel song 2048, a 64 channel one 768).
pub(crate) const PAGE_SAMPLES: usize = 2048 * 24;
/// Page frames are a whole number of this (and of the engine block).
const PAGE_ALIGN: usize = 128;
/// Pages in the pool; each one is allocated (by the reader) the first time it is used.
pub(crate) const MAX_PAGES: usize = 768;
/// Kept loaded after each section start.
pub(crate) const HEAD_FRAMES: u64 = RATE as u64 / 4;
/// Kept loaded ahead of each playhead, and at the start of the next setlist item (`READ_AHEAD` from its start).
pub(crate) const READ_AHEAD: u64 = RATE as u64;
/// Playheads the audio thread publishes (the runs of one block plan: a transition's two songs, their splices, a stop).
pub(crate) const PLAYHEADS: usize = 8;

/// Why a page is wanted, most urgent first: a playhead reads it next, the next item starts with it, a section head of
/// the playing song, a head of the next song, a head of another song the transport may play.
const CLASS_PLAYHEAD: u8 = 0;
const CLASS_NEXT_START: u8 = 1;
const CLASS_PLAYING_HEAD: u8 = 2;
const CLASS_NEXT_HEAD: u8 = 3;
const CLASS_PREDICTED_HEAD: u8 = 4;

/// Frames per page of a song `width` channels wide: the slot's samples, rounded down to whole blocks (at most
/// `PAGE_FRAMES`); a narrow song keeps the full page, a wide one gets a shorter page (CORE-API 11, 2026-11-30).
pub(crate) fn page_frames(width: usize) -> u64 {
    let frames = (PAGE_SAMPLES / width.max(1)) / PAGE_ALIGN * PAGE_ALIGN;
    frames.clamp(PAGE_ALIGN, PAGE_FRAMES) as u64
}

fn key(uid: u32, page: u64) -> u64 {
    ((uid as u64) << 32) | (page & 0xffff_ffff)
}

struct PageSlot {
    /// Odd while the reader rewrites the slot.
    seq: AtomicU32,
    /// `key(uid, page)`, 0 = empty.
    key: AtomicU64,
    frames: AtomicU32,
    width: AtomicU32,
    data: OnceLock<Box<[AtomicU32]>>,
}

struct Playhead {
    uid: AtomicU32,
    pos: AtomicU64,
}

/// Shared by the reader (writes pages) and the audio thread (reads them).
pub(crate) struct PagePool {
    slots: Box<[PageSlot]>,
    heads: [Playhead; PLAYHEADS],
}

impl PagePool {
    pub(crate) fn new() -> Arc<Self> {
        Self::with_slots(MAX_PAGES)
    }

    /// A pool of `slots` pages (tests run one too small on purpose).
    pub(crate) fn with_slots(count: usize) -> Arc<Self> {
        let slots = (0..count)
            .map(|_| PageSlot {
                seq: AtomicU32::new(0),
                key: AtomicU64::new(0),
                frames: AtomicU32::new(0),
                width: AtomicU32::new(0),
                data: OnceLock::new(),
            })
            .collect();
        Arc::new(PagePool {
            slots,
            heads: std::array::from_fn(|_| Playhead { uid: AtomicU32::new(0), pos: AtomicU64::new(0) }),
        })
    }

    /// Audio thread: where playhead `i` will read next (uid 0 = none).
    pub(crate) fn set_playhead(&self, i: usize, uid: u32, pos: u64) {
        if let Some(h) = self.heads.get(i) {
            h.pos.store(pos, Ordering::Relaxed);
            h.uid.store(uid, Ordering::Relaxed);
        }
    }

    fn playhead(&self, i: usize) -> (u32, u64) {
        let h = &self.heads[i];
        (h.uid.load(Ordering::Relaxed), h.pos.load(Ordering::Relaxed))
    }

    /// Audio thread: a run of the last block played song `uid`.
    pub(crate) fn plays(&self, uid: u32) -> bool {
        self.heads.iter().any(|h| h.uid.load(Ordering::Relaxed) == uid)
    }

    fn find(&self, k: u64, hint: &mut usize) -> Option<usize> {
        if self.slots.get(*hint).is_some_and(|s| s.key.load(Ordering::Relaxed) == k) {
            return Some(*hint);
        }
        let i = self.slots.iter().position(|s| s.key.load(Ordering::Relaxed) == k)?;
        *hint = i;
        Some(i)
    }

    /// Audio thread, no allocation: frames `pos .. pos + out.len() / width` of song `uid` (`width` channels per
    /// frame) into `out`; frames at or past `length` are silence. False when a frame inside the song was not loaded.
    pub(crate) fn read(&self, uid: u32, width: usize, pos: u64, length: u64, out: &mut [f32], hint: &mut usize) -> bool {
        out.fill(0.0);
        if width == 0 {
            return true;
        }
        let frames = out.len() / width;
        let page = page_frames(width);
        let mut complete = true;
        let mut i = 0;
        while i < frames {
            let p = pos + i as u64;
            if p >= length {
                break;
            }
            let off = (p % page) as usize;
            let n = (frames - i).min(page as usize - off).min((length - p) as usize);
            let index = p / page;
            let k = key(uid, index);
            let dst = &mut out[i * width..(i + n) * width];
            let ok = match self.find(k, hint) {
                Some(slot) => self.copy(slot, k, width, off, dst),
                None => false,
            };
            if !ok {
                dst.fill(0.0);
                complete = false;
            }
            i += n;
        }
        complete
    }

    /// Audio thread: every page of song `uid` that frames `from .. to` need is loaded, the one being written not yet (the
    /// transport asks before a transition or a start, so neither begins silent; CORE-API 11, 2026-11-30).
    pub(crate) fn ready(&self, uid: u32, width: usize, from: u64, to: u64, hint: &mut usize) -> bool {
        if width == 0 {
            return true;
        }
        let page = page_frames(width);
        let mut p = from;
        while p < to {
            let Some(slot) = self.find(key(uid, p / page), hint) else { return false };
            fence(Ordering::Acquire);
            if self.slots[slot].seq.load(Ordering::Relaxed) & 1 == 1 {
                return false;
            }
            p = (p / page + 1) * page;
        }
        true
    }

    fn copy(&self, slot: usize, k: u64, width: usize, off: usize, dst: &mut [f32]) -> bool {
        let s = &self.slots[slot];
        let before = s.seq.load(Ordering::Acquire);
        if before & 1 == 1 || s.key.load(Ordering::Relaxed) != k || s.width.load(Ordering::Relaxed) as usize != width {
            return false;
        }
        let Some(data) = s.data.get() else { return false };
        let n = dst.len() / width;
        let have = s.frames.load(Ordering::Relaxed) as usize;
        if off + n > have {
            return false;
        }
        let src = &data[off * width..(off + n) * width];
        for (d, x) in dst.iter_mut().zip(src) {
            *d = f32::from_bits(x.load(Ordering::Relaxed));
        }
        fence(Ordering::Acquire);
        s.seq.load(Ordering::Relaxed) == before
    }

    /// Reader thread: rewrites `slot` with `frames` frames of `width` channels.
    fn write(&self, slot: usize, k: u64, width: usize, frames: usize, data: &[f32]) {
        let s = &self.slots[slot];
        let buf = s.data.get_or_init(|| (0..PAGE_SAMPLES).map(|_| AtomicU32::new(0)).collect());
        let seq = s.seq.load(Ordering::Relaxed);
        s.seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        s.key.store(k, Ordering::Relaxed);
        s.width.store(width as u32, Ordering::Relaxed);
        s.frames.store(frames as u32, Ordering::Relaxed);
        for (d, x) in buf.iter().zip(&data[..frames * width]) {
            d.store(x.to_bits(), Ordering::Relaxed);
        }
        s.seq.store(seq.wrapping_add(2), Ordering::Release);
    }
}

/// One stem of a song as the reader loads it: its file, the channels of a page frame it fills, and where its audio
/// plays. A stem premixed into a rest bus also carries the saved level, pan and mute the pages bake in.
#[derive(Clone, Debug)]
pub(crate) struct StemSrc {
    pub path: PathBuf,
    /// The file's identity on disk when the song table was built: a re-import changes it, and the reader drops the
    /// handles it holds for the old take.
    pub stamp: Stamp,
    /// Its file's channels (1 or 2).
    pub channels: usize,
    /// First channel of the page frame it fills (a rest bus's two channels when premixed).
    pub channel: usize,
    /// Premixed into a rest bus of its target, at `db` and `pan` (a rest bus is a stereo part).
    pub premixed: bool,
    pub db: f32,
    pub pan: f32,
    pub mute: bool,
}

/// A stem file's identity on disk: its size and its modified time, read by the control thread when the song table is
/// built. A re-import brings a new take in under the same file name, so the pages that name the file change with it
/// and the reader stops reading the old one through the handle it still holds (CORE-API 11; review wave 1, finding 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Stamp {
    pub size: u64,
    pub modified: u128,
}

impl Stamp {
    /// The identity of the file at `path`; (0, 0) for a file that is not there, so the reader still tries it and says
    /// why it could not be read.
    pub(crate) fn of(path: &Path) -> Stamp {
        let Ok(meta) = std::fs::metadata(path) else { return Stamp { size: 0, modified: 0 } };
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        Stamp { size: meta.len(), modified }
    }
}

/// A song as the reader loads it.
#[derive(Clone, Debug)]
pub(crate) struct SongSrc {
    pub length: u64,
    pub width: usize,
    /// The song start, every section start and every arrangement block's start (with its early pickup).
    pub starts: Vec<u64>,
    pub stems: Vec<StemSrc>,
}

impl SongSrc {
    /// Frames per page of this song: its width decides, the slot stays the same number of samples.
    fn page(&self) -> u64 {
        page_frames(self.width.min(MAX_WIDTH))
    }
}

/// The songs whose pages the reader keeps beyond the playheads' read-ahead.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RelevantSongs {
    /// The next setlist item(s), each with the sample it starts at (a `start_section` starts at that section, else
    /// 0): its first second from there is loaded whole and its heads stay loaded. The same song may be next twice
    /// with different starts.
    pub next: Vec<(u32, u64)>,
    /// Other songs the transport may play: their heads stay loaded.
    pub predicted: Vec<u32>,
}

pub(crate) enum ReaderMsg {
    Song(u32, Arc<SongSrc>),
    /// The samples a song's pages keep a head of, changed: the same uid, so no page is loaded again
    /// (CORE-API 11, 2026-11-30 player phase 5).
    Heads(u32, Vec<u64>),
    /// Nothing plays a song's pages any more: its files are closed, those another song's pages read too are not.
    Forget(u32),
    /// Songs the transport may play next, by urgency.
    Relevant(RelevantSongs),
    /// Nothing is loaded while it is held (`EngineHandle::hold_stems`).
    #[cfg(feature = "test-support")]
    Hold(bool),
    /// Answered once everything wanted (heads and read-ahead of the current playheads) is loaded, at once while held.
    Sync(Sender<()>),
    Stop,
}

pub(crate) fn spawn_reader(
    pool: Arc<PagePool>,
    events: broadcast::Sender<EngineEvent>,
) -> std::io::Result<(Sender<ReaderMsg>, std::thread::JoinHandle<()>)> {
    let (tx, rx) = std::sync::mpsc::channel();
    let pages = pool.slots.len();
    let reader = Reader {
        pool,
        events,
        songs: HashMap::new(),
        relevant: RelevantSongs::default(),
        held: false,
        slot_of: HashMap::new(),
        key_of: vec![0; pages],
        class_of: vec![0; pages],
        files: HashMap::new(),
        warned: HashSet::new(),
        bad_samples: HashSet::new(),
        scratch: vec![0.0; PAGE_SAMPLES],
        decode: Vec::new(),
        syncs: Vec::new(),
    };
    let join = std::thread::Builder::new().name("wl-stems".into()).spawn(move || reader.run(rx))?;
    Ok((tx, join))
}

type Wav = hound::WavReader<BufReader<File>>;

struct Reader {
    pool: Arc<PagePool>,
    events: broadcast::Sender<EngineEvent>,
    songs: HashMap<u32, Arc<SongSrc>>,
    relevant: RelevantSongs,
    held: bool,
    slot_of: HashMap<u64, usize>,
    key_of: Vec<u64>,
    /// The class of the page in each slot, the same indexes as `key_of`.
    class_of: Vec<u8>,
    /// The open files. A re-import's new take is another file: the old take's handle reads on while a song plays from it
    /// (`ReaderMsg::Forget`).
    files: HashMap<(PathBuf, Stamp), Option<Wav>>,
    warned: HashSet<PathBuf>,
    /// The takes an alert named for samples past full scale, or that are not a number.
    bad_samples: HashSet<(PathBuf, Stamp)>,
    scratch: Vec<f32>,
    decode: Vec<f32>,
    syncs: Vec<Sender<()>>,
}

impl Reader {
    fn run(mut self, rx: Receiver<ReaderMsg>) {
        let mut idle = false;
        loop {
            let first = if idle {
                match rx.recv_timeout(Duration::from_millis(5)) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                None
            };
            let mut msgs: Vec<ReaderMsg> = first.into_iter().collect();
            msgs.extend(rx.try_iter());
            for m in msgs {
                match m {
                    ReaderMsg::Song(uid, src) => {
                        self.songs.insert(uid, src);
                    }
                    ReaderMsg::Heads(uid, starts) => {
                        if let Some(old) = self.songs.get(&uid) {
                            self.songs.insert(uid, Arc::new(SongSrc { starts, ..(**old).clone() }));
                        }
                    }
                    ReaderMsg::Forget(uid) => self.forget(uid),
                    ReaderMsg::Relevant(songs) => self.relevant = songs,
                    #[cfg(feature = "test-support")]
                    ReaderMsg::Hold(on) => self.held = on,
                    ReaderMsg::Sync(tx) => self.syncs.push(tx),
                    ReaderMsg::Stop => return,
                }
            }
            let desired = if self.held { Vec::new() } else { self.desired() };
            let wanted: HashSet<u64> = desired.iter().map(|(k, _)| *k).collect();
            let mut loaded = 0;
            let mut full = false;
            for &(k, class) in &desired {
                // A page a playhead moved onto changes class here: eviction must see its urgency, not the one it was
                // loaded for.
                match self.slot_of.get(&k) {
                    Some(&slot) => self.class_of[slot] = class,
                    None => {
                        let Some(slot) = self.free_slot(&wanted, class) else {
                            full = true;
                            break;
                        };
                        self.load(k, slot, class);
                        loaded += 1;
                        if loaded >= 16 {
                            break;
                        }
                    }
                }
            }
            let missing = desired.iter().any(|(k, _)| !self.slot_of.contains_key(k));
            if !missing || full {
                for tx in self.syncs.drain(..) {
                    let _ = tx.send(());
                }
            }
            idle = loaded == 0;
        }
    }

    /// Keys to keep loaded, most urgent first, each with its class: (a) the read-ahead of every playhead, (b) the
    /// first second of the next item(s), (c) the section heads of the playing song, nearest after its playhead first
    /// and then the earlier ones, (d) the heads of the next song, (e) the heads of the other predicted songs.
    fn desired(&self) -> Vec<(u64, u8)> {
        let mut out: Vec<(u64, u8)> = Vec::new();
        let mut seen: HashSet<u64> = HashSet::new();
        let mut playing: Vec<(u32, u64)> = Vec::new();
        for i in 0..PLAYHEADS {
            let (uid, pos) = self.pool.playhead(i);
            let Some(song) = (uid != 0).then(|| self.songs.get(&uid)).flatten() else { continue };
            playing.push((uid, pos));
            self.want(uid, song, pos, pos + READ_AHEAD, CLASS_PLAYHEAD, &mut out, &mut seen);
        }
        for &(uid, start) in &self.relevant.next {
            if let Some(song) = self.songs.get(&uid) {
                self.want(uid, song, start, start + READ_AHEAD, CLASS_NEXT_START, &mut out, &mut seen);
            }
        }
        for &(uid, pos) in &playing {
            let Some(song) = self.songs.get(&uid) else { continue };
            let mut starts = song.starts.clone();
            starts.sort_unstable();
            let after = starts.iter().copied().filter(|s| *s >= pos);
            let before = starts.iter().rev().copied().filter(|s| *s < pos);
            for start in after.chain(before) {
                self.want(uid, song, start, start + HEAD_FRAMES, CLASS_PLAYING_HEAD, &mut out, &mut seen);
            }
        }
        let next: Vec<u32> = self.relevant.next.iter().map(|&(uid, _)| uid).collect();
        let heads = [(&next, CLASS_NEXT_HEAD), (&self.relevant.predicted, CLASS_PREDICTED_HEAD)];
        for (list, class) in heads {
            for &uid in list {
                let Some(song) = self.songs.get(&uid) else { continue };
                let mut starts = song.starts.clone();
                starts.sort_unstable();
                for start in starts {
                    self.want(uid, song, start, start + HEAD_FRAMES, class, &mut out, &mut seen);
                }
            }
        }
        out
    }

    /// Adds the pages of `uid` that frames `from .. to` need, clipped to the song, at `class`.
    fn want(
        &self,
        uid: u32,
        song: &SongSrc,
        from: u64,
        to: u64,
        class: u8,
        out: &mut Vec<(u64, u8)>,
        seen: &mut HashSet<u64>,
    ) {
        let page = song.page();
        let (from, to) = (from.min(song.length), to.min(song.length));
        if from >= to {
            return;
        }
        for p in from / page..=(to - 1) / page {
            if seen.insert(key(uid, p)) {
                out.push((key(uid, p), class));
            }
        }
    }

    /// A slot for a page of `class`: an empty one, else one holding a page nothing wants, else the loaded page of the
    /// least urgent class, and only when that class is less urgent than `class` (never a playhead's read-ahead).
    fn free_slot(&mut self, wanted: &HashSet<u64>, class: u8) -> Option<usize> {
        let slot = match self.key_of.iter().position(|&k| k == 0) {
            Some(i) => i,
            None => match self.key_of.iter().position(|&k| k != 0 && !wanted.contains(&k)) {
                Some(i) => i,
                None => {
                    let mut pick: Option<usize> = None;
                    let mut worst = class;
                    for (i, &k) in self.key_of.iter().enumerate() {
                        if k == 0 || !wanted.contains(&k) || self.class_of[i] <= worst {
                            continue;
                        }
                        worst = self.class_of[i];
                        pick = Some(i);
                    }
                    pick?
                }
            },
        };
        let old = self.key_of[slot];
        if old != 0 {
            self.slot_of.remove(&old);
        }
        self.key_of[slot] = 0;
        self.class_of[slot] = 0;
        Some(slot)
    }

    fn load(&mut self, k: u64, slot: usize, class: u8) {
        let uid = (k >> 32) as u32;
        let page = k & 0xffff_ffff;
        let Some(song) = self.songs.get(&uid).cloned() else { return };
        let width = song.width.min(MAX_WIDTH);
        let frames_of_page = song.page();
        let start = page * frames_of_page;
        let frames = (song.length.saturating_sub(start)).min(frames_of_page) as usize;
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch[..frames * width].fill(0.0);
        for stem in &song.stems {
            if stem.channel + stem.channels <= width {
                self.load_stem(stem, start, frames, width, &mut scratch);
            }
        }
        self.pool.write(slot, k, width, frames, &scratch);
        self.scratch = scratch;
        self.key_of[slot] = k;
        self.class_of[slot] = class;
        self.slot_of.insert(k, slot);
    }

    fn forget(&mut self, uid: u32) {
        let Some(song) = self.songs.remove(&uid) else { return };
        for stem in &song.stems {
            let same = |s: &StemSrc| s.stamp == stem.stamp && s.path == stem.path;
            if !self.songs.values().any(|song| song.stems.iter().any(same)) {
                self.files.remove(&(stem.path.clone(), stem.stamp));
            }
        }
    }

    fn warn(&mut self, path: &PathBuf, what: String) {
        if self.warned.insert(path.clone()) {
            let _ = self.events.send(EngineEvent::Alert(Alert { level: AlertLevel::Warn, text: what }));
        }
    }

    /// Loads `frames` frames of one stem from song position `start`: its own channels when the audio thread sets its
    /// level, or its share of the target's rest bus at its saved level and pan (CORE-API 11, 2026-11-30).
    fn load_stem(&mut self, stem: &StemSrc, start: u64, frames: usize, width: usize, out: &mut [f32]) {
        let file = (stem.path.clone(), stem.stamp);
        if !self.files.contains_key(&file) {
            // The file changed under the pages (a re-import): the open handle still reads the old take. A new take says
            // why it cannot be read if it cannot.
            self.warned.remove(&stem.path);
            let opened = match hound::WavReader::open(&stem.path) {
                Ok(r) => Some(r),
                Err(e) => {
                    self.warn(&stem.path, format!("stem file {} cannot be read: {e}", stem.path.display()));
                    None
                }
            };
            self.files.insert(file.clone(), opened);
        }
        let mut failed: Option<String> = None;
        let mut decode = std::mem::take(&mut self.decode);
        decode.clear();
        let mut channels = 1usize;
        if let Some(Some(wav)) = self.files.get_mut(&file) {
            let spec = wav.spec();
            channels = spec.channels.max(1) as usize;
            if start < wav.duration() as u64 {
                match wav.seek(start as u32) {
                    Ok(()) => {
                        let want = frames * channels;
                        match spec.sample_format {
                            hound::SampleFormat::Float => {
                                for s in wav.samples::<f32>().take(want) {
                                    match s {
                                        Ok(x) => decode.push(x),
                                        Err(e) => {
                                            failed = Some(e.to_string());
                                            break;
                                        }
                                    }
                                }
                            }
                            hound::SampleFormat::Int => {
                                let scale = 1.0 / (1u64 << (spec.bits_per_sample.clamp(8, 32) - 1)) as f32;
                                for s in wav.samples::<i32>().take(want) {
                                    match s {
                                        Ok(x) => decode.push(x as f32 * scale),
                                        Err(e) => {
                                            failed = Some(e.to_string());
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => failed = Some(e.to_string()),
                }
            }
        }
        // A sample that is not a finite number would take every stem of its group with it: it is silence, or held at full
        // scale. One past full scale plays as it is, its level may bring it back; the device outputs hold what does not
        // come back (CORE-API 11, 2026-12-01).
        let mut bad = false;
        for x in decode.iter_mut() {
            bad |= x.is_nan() || x.abs() > 1.0;
            if !x.is_finite() {
                *x = if x.is_nan() { 0.0 } else { x.signum() };
            }
        }
        if bad && self.bad_samples.insert(file) {
            let text = format!(
                "stem file {} has samples past full scale or that are not a number: the outputs hold them at full scale or silent",
                stem.path.display()
            );
            let _ = self.events.send(EngineEvent::Alert(Alert { level: AlertLevel::Warn, text }));
        }
        if let Some(e) = failed {
            self.warn(&stem.path, format!("stem file {} failed while reading: {e}", stem.path.display()));
        }
        let (cl, cr) = (stem.channel, stem.channel + 1);
        if stem.premixed {
            // The rest bus: the saved level, mute and pan law, as every stem was mixed before phase 4.
            let [gl, gr] = crate::msg::stem_gains(Some(stem.db), stem.mute, stem.pan, channels);
            for (i, frame) in decode.chunks_exact(channels).take(frames).enumerate() {
                let r = if channels > 1 { frame[1] } else { frame[0] };
                out[i * width + cl] += frame[0] * gl;
                out[i * width + cr] += r * gr;
            }
        } else {
            // A stem the audio thread mixes itself: its channels, raw.
            for (i, frame) in decode.chunks_exact(channels).take(frames).enumerate() {
                for (c, x) in frame.iter().take(stem.channels).enumerate() {
                    out[i * width + stem.channel + c] += x;
                }
            }
        }
        self.decode = decode;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    /// Frames of song `uid` at `pos` read back from the pool, and whether every page of the range was loaded.
    fn read(pool: &PagePool, uid: u32, width: usize, pos: u64, length: u64, frames: usize) -> (bool, Vec<f32>) {
        let mut out = vec![0.0; frames * width];
        let mut hint = 0;
        let complete = pool.read(uid, width, pos, length, &mut out, &mut hint);
        (complete, out)
    }

    #[test]
    fn a_page_of_any_width_holds_the_same_samples_and_reads_back_its_own_borders() {
        let pool = PagePool::new();
        const LENGTH: u64 = 8_000;
        // A narrow song keeps 2048 frames; a wide one (40 channels) gets floor(2048 * 24 / 40) rounded down to 128.
        for (width, page) in [(2usize, 2048usize), (40, 1152)] {
            assert_eq!(page_frames(width) as usize, page, "the page of a {width} channel song");
            for p in 0..2u64 {
                let data: Vec<f32> =
                    (0..page * width).map(|i| (p as usize * page + i / width) as f32 * 0.0125).collect();
                pool.write(p as usize, key(7, p), width, page, &data);
            }
            // A block that starts 64 frames before the page border and runs 64 frames past it.
            let pos = page as u64 - 64;
            let (complete, out) = read(&pool, 7, width, pos, LENGTH, 128);
            assert!(complete, "{width} channels: a block across the page border");
            for i in 0..128 {
                let want = (pos as usize + i) as f32 * 0.0125;
                let got = out[i * width];
                assert!((got - want).abs() < 1e-3, "{width} channels, frame {i}: {got} != {want}");
            }
            // One page past what was written is not loaded: the reader never answers for a page that is not there.
            assert!(!read(&pool, 7, width, 2 * page as u64, LENGTH, 128).0, "{width} channels: a page never written");
        }
    }

    /// A song as the reader loads it, with no stems: its pages hold silence, which still proves a page is there.
    fn sound(width: usize, sections: usize, length: u64) -> Arc<SongSrc> {
        let starts = (0..sections as u64).map(|i| i * length / sections as u64).collect();
        Arc::new(SongSrc { length, width, starts, stems: Vec::new() })
    }

    /// Waits until the reader holds everything it wants (or cannot hold more).
    fn sync(tx: &Sender<ReaderMsg>) {
        let (done, wait) = channel();
        let _ = tx.send(ReaderMsg::Sync(done));
        wait.recv_timeout(Duration::from_secs(30)).expect("the reader syncs");
    }

    #[test]
    fn a_full_pool_still_loads_the_read_ahead_and_the_start_of_the_next_song() {
        // A page of a 64 channel song is 768 frames, so a second of one is 63 pages: two of those fit, their heads
        // (16 pages each) far more than the pool holds.
        let pool = PagePool::with_slots(140);
        // Three songs of 20 sections and 64 channels: far more section heads than the pool holds.
        let (length, width) = (240_000, MAX_WIDTH);
        let reader = spawn_reader(pool.clone(), broadcast::channel(16).0).expect("the reader starts");
        for uid in 1..=3 {
            let _ = reader.0.send(ReaderMsg::Song(uid, sound(width, 20, length)));
        }
        let _ = reader.0.send(ReaderMsg::Relevant(RelevantSongs { next: vec![(3, 0)], predicted: vec![2] }));
        let pos = 160_000;
        pool.set_playhead(0, 1, pos);
        sync(&reader.0);
        assert!(read(&pool, 1, width, pos, length, READ_AHEAD as usize).0, "the second ahead of the playhead");
        assert!(read(&pool, 3, width, 0, length, READ_AHEAD as usize).0, "the first second of the next song");
        let _ = reader.0.send(ReaderMsg::Stop);
        let _ = reader.1.join();
    }

    #[test]
    fn a_page_still_being_written_is_not_ready() {
        // The reader names a page before its samples are in: a start that begins there would play it as silence.
        let pool = PagePool::with_slots(1);
        pool.write(0, key(7, 0), 2, 1_000, &[0.5; 2_000]);
        assert!(pool.ready(7, 2, 0, 1_000, &mut 0));
        pool.slots[0].seq.fetch_add(1, Ordering::Relaxed);
        assert!(!pool.ready(7, 2, 0, 1_000, &mut 0), "its first half is written");
    }

    #[test]
    fn the_next_item_is_loaded_from_its_own_start_after_sync() {
        let pool = PagePool::new();
        let (length, width) = (240_000, 4);
        let reader = spawn_reader(pool.clone(), broadcast::channel(16).0).expect("the reader starts");
        // Five sections 1 s apart: a section head covers 0.25 s, so a head alone never holds a whole second.
        let _ = reader.0.send(ReaderMsg::Song(1, sound(width, 5, length)));
        // The next setlist item starts at its third section (96 000), not at the top of its song.
        let start = 96_000;
        let _ = reader.0.send(ReaderMsg::Relevant(RelevantSongs { next: vec![(1, start)], predicted: Vec::new() }));
        sync(&reader.0);
        assert!(read(&pool, 1, width, start, length, READ_AHEAD as usize).0, "the first second from the item's start");
        // A second is kept from the item's start, not from the top of the song: only a head is there.
        let after_head = READ_AHEAD - HEAD_FRAMES;
        assert!(!read(&pool, 1, width, HEAD_FRAMES, length, after_head as usize).0, "no second loaded from 0");
        let _ = reader.0.send(ReaderMsg::Stop);
        let _ = reader.1.join();
    }
}
