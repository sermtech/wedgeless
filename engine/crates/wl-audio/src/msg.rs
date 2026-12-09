//! What crosses between the control thread and the audio thread. Every queue is a lock-free SPSC ring (rtrb); the
//! audio side never allocates or frees: what it replaces goes back as `Trash` and is dropped on the control thread.
use crate::consts::*;
use crate::core::Bus;
use crate::pad::PadBuf;
use crate::stems::{MAX_WIDTH, PLAYHEADS};
use wl_dsp::chain::CompiledChain;
use wl_dsp::module::Module;
use arrayvec::ArrayVec;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::Thread;
use wl_core::cues::CueWordTable;
use wl_core::safety::{Envelope, EnvelopeTrigger};
use wl_core::transport::{Catalog, TransportMachine};
use wl_core::types::{Db, ErrorCode, Safety, TransportCmd};

/// One musician's resolved mix: linear [left, right] gain per source (pan law included), master, tone, ceiling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MixGains {
    pub send: [[f32; 2]; MAX_SOURCES],
    pub master: f32,
    pub tilt_db: f32,
    pub ceiling_db: f32,
}

/// Where a song bus plays. A group's ears carry every stem of the group; its house only the stems with `house: true`
/// (CORE-API 4 and 11, 2026-11-30).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BusTarget {
    /// A group in the ears only: the stem has `house: false`.
    Group(u8),
    /// A group in the ears and in the house: the stem has `house: true`.
    GroupHouse(u8),
    Click,
    Guide,
}

/// Most buses a song mixes its stems into (its groups' ears and houses, click and guide): one rest bus each for the
/// stems that do not fit a page's channels (CORE-API 11, 2026-11-30). Two channels per bus, so a 64 channel page frame
/// holds this many: `song.save` refuses a song that needs more (`wl_core::types::limits::SONG_BUSES`).
pub(crate) const MAX_SONG_BUSES: usize = MAX_WIDTH / 2;
/// Most parts a song's page frame can hold: every channel settable by `tracks.set_stem`, plus one rest bus per bus.
pub(crate) const MAX_SONG_PARTS: usize = MAX_WIDTH + MAX_SONG_BUSES;

/// One part of a song's page frame: the channels of one target.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StemPart {
    /// First channel of the part in a frame.
    pub channel: u16,
    /// 1 or 2.
    pub channels: u8,
    pub target: BusTarget,
    /// A stem `tracks.set_stem` can set: the audio thread applies its ramped gain and its pan. A rest bus (the stems
    /// past the page's channels, premixed) has its level, pan and mute baked in and plays at 1.
    pub live: bool,
    /// The pan law per side; a rest bus is [1, 1].
    pub pan: [f32; 2],
    /// The gain per side now, where it ramps to, and the frames of ramp left.
    pub gain: [f32; 2],
    pub target_gain: [f32; 2],
    pub step: [f32; 2],
    pub left: u32,
}

/// The pan law of one stem, per side (CORE-API 11, 2026-11-30): a mono stem an equal-power pan, a stereo one damped
/// on the side it moves away from. The reader bakes it into a rest bus too.
pub(crate) fn pan_law(pan: f32, channels: usize) -> [f32; 2] {
    let pan = if pan.is_finite() { pan.clamp(-1.0, 1.0) } else { 0.0 };
    if channels == 1 {
        let theta = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
        [theta.cos(), theta.sin()]
    } else {
        [(1.0 - pan).min(1.0), (1.0 + pan).min(1.0)]
    }
}

/// The gain of a stem's level and mute (`db` null = silence).
pub(crate) fn level_gain(db: Db, mute: bool) -> f32 {
    match db {
        Some(db) if !mute && db.is_finite() => db_to_gain(db),
        _ => 0.0,
    }
}

/// The gain a stem plays at: its level and mute, times its pan law (CORE-API 11, 2026-11-30).
pub(crate) fn stem_gains(db: Db, mute: bool, pan: f32, channels: usize) -> [f32; 2] {
    let g = level_gain(db, mute);
    let [l, r] = pan_law(pan, channels);
    [g * l, g * r]
}

/// A catalog song as the audio thread plays it: its stem pages (by uid) hold `width` channels per frame, and `parts`
/// says where each part's channels sit and where they play. Its gain state is the audio thread's; it survives a
/// catalog swap of the same song (`core::swap_songs`).
pub(crate) struct SongAudio {
    pub uid: u32,
    /// The saved song it was made from: every save that changes the song has another one, also on the same pages.
    pub rev: u32,
    pub length: u64,
    pub width: u16,
    pub parts: Vec<StemPart>,
}

/// Indexed like the catalog (`SongKey(i)` is `songs[i]`); swapped with it at the same block.
pub(crate) struct SongTable {
    pub songs: Vec<SongAudio>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum RouteSrc {
    /// A source of the table (not delayed).
    Source(u16),
    /// A group on a house output, through the house delay.
    Delayed(u8),
    /// `house` on a house output: the sum of every group, through the house delay.
    DelayedHouse,
    /// A musician's mix after its phone bus.
    Mix { slot: u8, epoch: u32 },
    /// The solo bus after the listen limiter.
    Listen,
}

/// One patch output: device channel `ch` (0-based; `ch + 1` too when stereo).
#[derive(Clone, Debug)]
pub(crate) struct OutRoute {
    pub ch: u16,
    pub stereo: bool,
    pub src: RouteSrc,
    /// A mix output patched while that mix already played on another output: its own safe start and fade-in, set by
    /// the audio thread when the table arrives (CORE-API 8 and 11). None: the output follows its mix's monitor path.
    pub ramp: Option<Envelope>,
}

pub(crate) struct RoutingTable {
    pub routes: Vec<OutRoute>,
    /// Per source: a stereo pair (inputs per the patch; groups, click, guide and returns always).
    pub stereo: [bool; MAX_SOURCES],
    /// Input channels that are the first channel of a patch input.
    pub in_used: [bool; MAX_IN],
}

/// One soloed source: before any mix (`slot` None) or as heard in that musician's mix; or, with `whole_mix`, that
/// musician's whole mix after its phone bus (`slot` is then always set and `src` is not used).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Solo {
    pub src: u16,
    pub slot: Option<(u8, u32)>,
    pub whole_mix: bool,
    /// The stem of a song the solo is (`solo.set {source: "stem:<id>"}`): its uid and its part, heard before its
    /// level (CORE-API 11, 2026-11-30).
    pub stem: Option<(u32, u16)>,
}

pub(crate) type SoloTable = ArrayVec<Solo, MAX_SOLOS>;

/// A listener path of one musician's mix: safe start and fade-in are per path (CORE-API 8 and 11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Listener {
    /// The phone stream (packets).
    Phone,
    /// The mix on its monitor (or confirmed house) outputs.
    Monitor,
}

/// The `SongAudio::rev` of the songs that began before the catalog that changes them reached the audio thread: they keep
/// it (CORE-API 11, 2026-11-30). At most two songs, four splices and the outgoing song's own ramp.
pub(crate) type Kept = ArrayVec<u32, PLAYHEADS>;

pub(crate) enum ToAudio {
    Transport { seq: u64, cmd: Box<TransportCmd> },
    /// The songs from index `own` on are in it only for what sounds: the save deleted them.
    Catalog { catalog: Arc<Catalog>, songs: Box<SongTable>, own: usize },
    AddBus { slot: u8, bus: Box<Bus> },
    RemoveBus { slot: u8 },
    Gains { slot: u8, epoch: u32, gains: Box<MixGains> },
    Safety { slot: u8, epoch: u32, safety: Safety },
    Trigger { slot: u8, epoch: u32, path: Listener, trigger: EnvelopeTrigger },
    FadeAll,
    Unfade,
    Routing(Box<RoutingTable>),
    Strip { ch: u8, chain: Option<Box<dyn CompiledChain>> },
    StripParam { ch: u8, module: u16, param: u16, value: f32 },
    StripBypass { ch: u8, module: u16, bypass: bool },
    FxModule { fx: u8, module: Box<dyn Module> },
    FxParam { fx: u8, index: u16, value: f32 },
    FxSend { ch: u8, fx: u8, gain: f32 },
    GroupLevel { group: u8, gain: f32 },
    GroupMute { group: u8, on: bool },
    HouseDelay { samples: u32 },
    Solos(Box<SoloTable>),
    /// The pad (CORE-API 11, 2026-11-30): its settings and, when it changed, the voice it plays. Not boxed: the
    /// audio thread would free the box. Its buffer is made on the control thread and goes back as trash.
    Pad(PadMsg),
    /// The spoken cues (CORE-API 11, 2026-11-30 player phase 5): their level, the pack's decoded words, and the word
    /// table the transport says them by. The pack goes back as trash; the table through the machine.
    Cue(CueMsg),
    Shutdown,
}

/// The pad as the control thread hands it to the audio thread (CORE-API 11, 2026-11-30): everything it plays with, so
/// a level change is one small message and never restarts the loop; the voice id says whether the sound is a new one.
pub(crate) struct PadMsg {
    pub on: bool,
    /// The `pads` group, when the library has one.
    pub group: Option<u8>,
    /// The level as a gain (`db` null = silence).
    pub gain: f32,
    /// The on/off fade and a key or sound crossfade, in frames.
    pub fade_frames: u32,
    pub voice: PadVoiceMsg,
}

/// The voice a `PadMsg` brings.
pub(crate) enum PadVoiceMsg {
    /// The voice that plays stays (a level, fade or group change).
    Keep,
    /// Play this one, crossfading the others out over the fade.
    Play { id: u64, buf: Box<PadBuf> },
    /// No file to play (none chosen, or the key has none): the voices fade out.
    Silent,
}

/// The spoken cues as the control thread hands them over (CORE-API 11, 2026-11-30 player phase 5).
pub(crate) struct CueMsg {
    /// `player.cues.db` as a gain (null or off = silence).
    pub gain: f32,
    /// The pack's decoded words; None = no cues (off, a missing pack, or one with no word at all).
    pub pack: Option<Arc<crate::cue::CuePack>>,
    /// The word every section of every song speaks, by the catalog's song order; None = no cues.
    pub words: Option<Arc<CueWordTable>>,
}

/// From the audio thread: what it applied and at which engine sample (the control thread replays it on its mirror).
pub(crate) enum Report {
    Applied { seq: u64, at: u64, result: Result<(), ErrorCode> },
    /// A new catalog took effect; `applied` counts the catalogs the audio thread has applied, so a report the ring
    /// could not take is caught up (CORE-API 11, 2026-11-30).
    Catalog { at: u64, applied: u64, kept: Kept },
    /// The audio thread answered the transition due in that block from its page pool: `go` starts it, `!go` holds it
    /// (the item plays to its end and the next one starts as `auto_next`; CORE-API 11, 2026-11-30).
    Transition { at: u64, go: bool },
    /// The audio thread found the start due in that block loaded in its page pool: it begins there (CORE-API 11,
    /// 2026-11-30).
    Start { at: u64 },
}

impl Report {
    /// The engine sample it happened at: what a snapshot covers (CORE-API 11, 2026-11-30).
    pub(crate) fn at(&self) -> u64 {
        match self {
            Report::Applied { at, .. }
            | Report::Catalog { at, .. }
            | Report::Transition { at, .. }
            | Report::Start { at } => *at,
        }
    }
}

/// The audio thread's whole transport, sent when a report could not be recorded: the control thread rebuilds its
/// mirror from it instead of drifting (CORE-API 11, 2026-11-30). Taken at the end of a block, so every report of that
/// block is already in it and every later one carries an `at` of the next block or beyond.
#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    pub machine: TransportMachine,
    /// The catalogs the audio thread has applied (`Report::Catalog::applied`).
    pub catalogs: u64,
    /// What the last of them left as it was (`Report::Catalog::kept`).
    pub kept: Kept,
    /// The last command it applied: a command up to it whose report was lost is answered with an error.
    pub applied_seq: u64,
    /// Reports the ring could not take since the engine started.
    pub drops: u64,
}

/// Replaced objects, dropped on the control thread.
#[allow(dead_code)]
pub(crate) enum Trash {
    Cmd(Box<TransportCmd>),
    Catalog(Arc<Catalog>, Box<SongTable>),
    /// A catalog the transport machine let go of (`TransportMachine::take_released`).
    Retired(Arc<Catalog>),
    Bus(Box<Bus>),
    Gains(Box<MixGains>),
    Routing(Box<RoutingTable>),
    Chain(Box<dyn CompiledChain>),
    Module(Box<dyn Module>),
    Solos(Box<SoloTable>),
    /// A pad buffer the audio thread replaced (CORE-API 11, 2026-11-30).
    Pad(Box<PadBuf>),
    /// A cue pack or a word table the audio thread replaced (CORE-API 11, 2026-11-30 player phase 5).
    CuePack(Arc<crate::cue::CuePack>),
    CueWords(Arc<CueWordTable>),
    /// A snapshot the one-slot ring could not take: it goes back like everything else, never freed on the audio
    /// thread (CORE-API 11, 2026-11-30).
    Snapshot(Snapshot),
}

/// One engine block of one musician's mix, s16 stereo, before the packet thread gives it a sequence number.
pub(crate) struct PacketFrame {
    pub slot: u8,
    pub epoch: u32,
    pub flags: u8,
    pub capture_us: u64,
    pub pcm: [i16; 2 * BLOCK],
}

/// Peaks (linear) since the last frame.
pub(crate) struct MeterFrame {
    pub inputs: [f32; MAX_IN],
    /// Each group in the house: after its level and mute.
    pub groups: [f32; MAX_GROUPS],
    /// Each group in the ears: before its level and mute.
    pub group_sources: [f32; MAX_GROUPS],
    /// The first `stem_count` parts of the playing song's stems, after their levels (CORE-API 11, 2026-11-30), and
    /// that song's uid (0 = nothing plays).
    pub stems: [f32; MAX_SONG_PARTS],
    pub stem_count: u8,
    pub stem_song: u32,
    pub outputs: [f32; MAX_OUT],
    /// Click, guide, reverb return, delay return and `house`, in that order.
    pub misc: [f32; 5],
    /// Per musician slot.
    pub mixes: [MixMeter; MAX_MUSICIANS],
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MixMeter {
    pub epoch: u32,
    pub left: f32,
    pub right: f32,
    /// Most limiter gain reduction, dB.
    pub gr_db: f32,
}

/// State every thread reads without locks.
pub(crate) struct Shared {
    /// The end of the last engine block the audio thread rendered.
    pub rendered_end: AtomicU64,
    pub control: OnceLock<Thread>,
    pub packet: OnceLock<Thread>,
    /// A device is open and running (else the packet thread sends silence packets).
    pub device_up: AtomicBool,
    /// Slots that have a phone stream (the audio thread makes packet frames only for these).
    pub phone_wanted: [AtomicBool; MAX_MUSICIANS],
    pub underruns: AtomicU64,
    pub packet_drops: AtomicU64,
    pub fifo_xruns: AtomicU64,
}

impl Shared {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Shared {
            rendered_end: AtomicU64::new(0),
            control: OnceLock::new(),
            packet: OnceLock::new(),
            device_up: AtomicBool::new(false),
            phone_wanted: std::array::from_fn(|_| AtomicBool::new(false)),
            underruns: AtomicU64::new(0),
            packet_drops: AtomicU64::new(0),
            fifo_xruns: AtomicU64::new(0),
        })
    }

    pub(crate) fn wake_control(&self) {
        if let Some(t) = self.control.get() {
            t.unpark();
        }
    }

    pub(crate) fn wake_packet(&self) {
        if let Some(t) = self.packet.get() {
            t.unpark();
        }
    }

    pub(crate) fn rendered_end(&self) -> u64 {
        self.rendered_end.load(Ordering::Acquire)
    }
}
