//! The control thread: takes `EngineCommand`s, prepares what the audio thread needs (strips, phone buses, gain
//! tables, routing, song tables) and hands it over through the lock-free ring; owns the device (open, loss, retry
//! every 2 s); keeps a mirror of the transport in step with the audio thread's (same commands at the same samples,
//! same blocks) for the `transport` push, MIDI cues and replies, so nothing that allocates runs on the audio thread.
use crate::backend::{rate_fault, AudioBackend, AudioCallback, AudioIo, DeviceFault, DeviceInfo, DeviceListing, FaultCallback, OpenTarget};
use crate::command::Reply;
use crate::consts::*;
use crate::core::{Bus, Core, CoreCell, CoreQueues};
use crate::cue::CueLoader;
use crate::dsp;
use crate::event::{EngineEvent, Meters};
use crate::msg::*;
use crate::pad::{PadLoader, PAD_GROUP};
use crate::packets::PhoneReg;
use crate::stems::{PagePool, RelevantSongs, ReaderMsg, SongSrc, Stamp, StemSrc, MAX_WIDTH};
use crate::{EngineCommand, EngineConfig, EngineError};
use wl_dsp::chain::ChainCompiler;
use wl_dsp::graph::GraphCompiler;
use wl_dsp::model::{Activity, ChainSpec, ParamValue};
use wl_dsp::module::Registry;
use rtrb::{Consumer, Producer};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, oneshot};
use wl_core::midi::Cue;
use wl_core::mixer;
use wl_core::routing;
use wl_core::timing::{ArrTimeline, Timeline};
use wl_core::transport::{Catalog, TransportEvent, TransportMachine};
use wl_core::types::limits::{GROUP_LEVEL_MAX_DB, SEND_MAX_DB};
use wl_core::types::{
    Alert, AlertLevel, BufferMode, Db, DelayFlavor, Device, DeviceErrorReason, DeviceStatus, ErrorCode, FxKind, FxSet, FxState,
    GroupId, GroupLevel, GroupMute, Mix, MusicianId, OutputKind, PadLive, Patch, QueueEntry, Rejection,
    ReverbFlavor, Safety, SendState, Setlist, SetlistItem, SetlistSelect, Song, SongId, SoloSet, Source, Stem, StemId,
    StemRole, StopWhen,
    StripActivity, StripSet, Tone,
    TransportCmd, TransportInfo, TransportState, TransportStop,
};

const RETRY: Duration = Duration::from_secs(2);
const TRANSPORT_PUSH: Duration = Duration::from_millis(250);
/// How long the control thread waits for the audio core to come back from a stopped device callback.
const CORE_BACK: Duration = Duration::from_secs(10);
/// A held song (`song_audio`) is let go this long after it stopped playing: past the 50 ms stop ramp and the 5 ms
/// splice, so its tail never reads audio that is not loaded.
const HOLD_TAIL: u64 = RATE as u64 / 10;

/// What the handle sees without asking the control thread.
pub(crate) struct Status {
    pub transport: Mutex<TransportInfo>,
    pub device: Mutex<DeviceStatus>,
    pub devices: Mutex<Result<Vec<DeviceListing>, DeviceFault>>,
    /// The device the engine runs or retries (`EngineHandle::selected_device`).
    pub selected: Mutex<Option<Device>>,
}

impl Status {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Status {
            transport: Mutex::new(TransportInfo::default()),
            device: Mutex::new(DeviceStatus { ok: false, reason: None, message: None, opened: None }),
            // No list has been made yet: a listing that fails before one does stores its fault (a failure after a good
            // list keeps that list, `refresh_devices`).
            devices: Mutex::new(Err(DeviceFault {
                reason: DeviceErrorReason::OpenFailed,
                message: "the audio devices have not been listed yet".into(),
            })),
            selected: Mutex::new(None),
        })
    }
}

/// A command whose answer was lost (a report the ring could not take) is answered with this `device_error`, and the
/// desk re-reads the transport the rebuild pushes (CORE-API 11, 2026-11-30).
const LOST_REPORT: &str =
    "the engine's transport reports fell behind: the command may or may not have run, the desk re-read the transport";

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) enum Ctl {
    Cmd(EngineCommand, oneshot::Sender<Reply>),
    Fault(DeviceFault),
    Flush(Sender<()>),
    /// `EngineHandle::hold_control`.
    #[cfg(feature = "test-support")]
    Hold(Sender<()>, Receiver<()>),
}

pub(crate) struct ControlParts {
    pub to_audio: Producer<ToAudio>,
    pub reports: Consumer<Report>,
    pub snapshot: Consumer<Snapshot>,
    pub trash: Consumer<Trash>,
    pub meters: Consumer<MeterFrame>,
    pub core_q: CoreQueues,
    pub pool: Arc<PagePool>,
    pub shared: Arc<Shared>,
    pub status: Arc<Status>,
    pub events: broadcast::Sender<EngineEvent>,
    pub reader: Sender<ReaderMsg>,
    pub phones: Arc<PhoneReg>,
    pub ctl_tx: Sender<Ctl>,
}

struct Musician {
    slot: usize,
    epoch: u32,
    mix: Mix,
    safety: Safety,
    /// The phone joined at least once (a later join is a reconnect).
    joined_once: bool,
}

struct PendingCmd {
    cmd: TransportCmd,
    by: String,
    reply: Option<oneshot::Sender<Reply>>,
}

impl PendingCmd {
    /// Answers whoever waits for this command; an engine's own command has nobody.
    fn answer(self, result: Reply) {
        if let Some(tx) = self.reply {
            let _ = tx.send(result);
        }
    }
}

fn not_found(what: impl Into<String>) -> Rejection {
    Rejection::new(ErrorCode::NotFound, what)
}

/// Adds a next item's song and the sample it starts at, once: the same song may be next twice with different starts.
fn add_next(next: &mut Vec<(SongId, u64)>, song: &SongId, start: u64) {
    if !next.iter().any(|(id, at)| id == song && *at == start) {
        next.push((song.clone(), start));
    }
}

fn dsp_rejection(e: wl_dsp::error::DspError) -> Rejection {
    Rejection::new(ErrorCode::OutOfRange, e.to_string())
}

fn balance(send: &SendState) -> [f32; 2] {
    let Some(db) = send.db.filter(|d| d.is_finite() && !send.mute) else { return [0.0; 2] };
    let g = db_to_gain(db.min(SEND_MAX_DB));
    let pan = if send.pan.is_finite() { send.pan.clamp(-1.0, 1.0) } else { 0.0 };
    [g * (1.0 - pan).min(1.0), g * (1.0 + pan).min(1.0)]
}

/// An effect send (null..+6 dB) as a linear gain; null is none.
fn fx_send_gain(db: Db) -> f32 {
    db.filter(|d| d.is_finite()).map_or(0.0, |d| db_to_gain(d.min(GROUP_LEVEL_MAX_DB)))
}

fn ceiling(gains: &MixGains, safety: &Safety) -> f32 {
    let c = gains.ceiling_db.min(safety.ceiling_db);
    if c.is_finite() { c.clamp(-12.0, 0.0) } else { -12.0 }
}

fn reverb_name(f: ReverbFlavor) -> &'static str {
    match f {
        ReverbFlavor::Room => "room",
        ReverbFlavor::Hall => "hall",
        ReverbFlavor::Plate => "plate",
    }
}

fn delay_name(f: DelayFlavor) -> &'static str {
    match f {
        DelayFlavor::Clean => "clean",
        DelayFlavor::Tape => "tape",
    }
}

/// What a song's pages hold: its folder, its length and section starts, and each stem's file, the file's identity on
/// disk, its channels and place in a frame (a stem premixed into a rest bus also bakes in its saved level, pan and
/// mute). Nothing else: levels, mutes, pans, groups, names and titles of the stems a page mixes itself are not in it,
/// so saving them never reloads the pages of the song that plays (CORE-API 11, 2026-11-30). A re-import keeps the stem
/// file names and brings new audio: the file's size and modified time in the key are what makes those new pages.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PageKey {
    dir: PathBuf,
    length: u64,
    starts: Vec<u64>,
    /// (file, its identity on disk, its channels, the page channel it fills, the level, pan and mute a rest bus bakes
    /// in).
    stems: Vec<(PathBuf, Stamp, usize, usize, Option<(u32, u32, bool)>)>,
}

/// A song's pages laid out: its width in channels, the stems the reader loads, the parts the audio thread plays, and
/// the stem id of each part (`None` for a rest bus).
struct Layout {
    width: usize,
    stems: Vec<StemSrc>,
    parts: Vec<StemPart>,
    ids: Vec<Option<StemId>>,
}

impl Layout {
    /// The page identity of these pages (`PageKey`): every stem's file and its identity on disk, its channels and
    /// place, and the level, pan and mute a rest bus bakes in.
    fn key(&self, song: &Song, dir: &Path) -> PageKey {
        let stems = self
            .stems
            .iter()
            .map(|s| {
                let baked = s.premixed.then(|| (s.db.to_bits(), s.pan.to_bits(), s.mute));
                (s.path.clone(), s.stamp, s.channels, s.channel, baked)
            })
            .collect();
        PageKey { dir: dir.to_path_buf(), length: song.length_samples, starts: starts_of(song), stems }
    }
}

/// The song start and every section start, sorted and without repeats: what makes a song's pages what they are (a
/// section start is where a jump lands, and a section's start is no arrangement's business).
fn starts_of(song: &Song) -> Vec<u64> {
    let mut starts: Vec<u64> = std::iter::once(0).chain(song.sections.iter().map(|s| s.start_sample)).collect();
    starts.sort_unstable();
    starts.dedup();
    starts
}

/// The samples the reader keeps a head of: the song start, every section start and every arrangement block's start,
/// with the early pickup a block keeps (CORE-API 11, 2026-11-30 player phase 5), sorted and without repeats. A block
/// start is no part of a song's page identity: changing an arrangement never loads the pages of a song again, it only
/// moves its heads.
fn heads_of(song: &Song) -> Vec<u64> {
    let mut starts = starts_of(song);
    if !song.arrangements.is_empty() {
        if let Ok(timeline) = Timeline::new(song) {
            for arrangement in &song.arrangements {
                for block in ArrTimeline::new(song, &timeline, arrangement).blocks() {
                    starts.push(block.start);
                }
            }
        }
    }
    starts.sort_unstable();
    starts.dedup();
    starts
}

/// A song's pages: their identity, the song as it was when they were made, their uid and what the audio thread knows that
/// song by (`SongAudio::rev`).
struct Pages {
    key: PageKey,
    song: Song,
    uid: u32,
    rev: u32,
    /// The samples the reader keeps a head of (`heads_of` of `song`): its sections' and its arrangements' block
    /// starts, so a splice lands on loaded pages (CORE-API 11, 2026-11-30 player phase 5).
    heads: Vec<u64>,
    /// The width and parts these pages play with, and the stem id of each part (`None` for a rest bus): a held song keeps
    /// playing with them, whatever ids a save gives the same files.
    width: u16,
    parts: Vec<StemPart>,
    ids: Vec<Option<StemId>>,
}

pub(crate) struct Control<B: AudioBackend> {
    backend: B,
    core: Option<Box<Core>>,
    core_home_tx: Sender<Box<Core>>,
    core_home_rx: Receiver<Box<Core>>,
    ctl_tx: Sender<Ctl>,
    to_audio: Producer<ToAudio>,
    reports: Consumer<Report>,
    /// The audio thread's state after a report was lost (CORE-API 11, 2026-11-30).
    snapshot: Consumer<Snapshot>,
    trash: Consumer<Trash>,
    meters: Consumer<MeterFrame>,
    shared: Arc<Shared>,
    status: Arc<Status>,
    events: broadcast::Sender<EngineEvent>,
    reader: Sender<ReaderMsg>,
    phones: Arc<PhoneReg>,
    registry: Registry,
    compiler: GraphCompiler,
    device: Option<Device>,
    /// The device that opened, and the target it opened (`open`): a Windows default device is an endpoint of the
    /// moment, and the retry after a loss opens that same endpoint, never the new default (CORE-API 11, 2026-11-30).
    resolved: Option<(Device, OpenTarget)>,
    running: bool,
    opened_once: bool,
    retry_at: Option<Instant>,
    dev_info: Option<DeviceInfo>,
    patch: Option<Patch>,
    strip_specs: BTreeMap<u32, ChainSpec>,
    fx_state: FxState,
    musicians: BTreeMap<MusicianId, Musician>,
    slot_of: Vec<Option<MusicianId>>,
    next_gen: u32,
    ears_faded: bool,
    groups: Vec<GroupId>,
    solos: Vec<(Source, Option<MusicianId>)>,
    library: PathBuf,
    catalog: Arc<Catalog>,
    catalogs_alive: Vec<Arc<Catalog>>,
    /// The catalogs the audio thread is still to report, each with the number of songs that are its own.
    catalog_queue: VecDeque<(Arc<Catalog>, usize)>,
    /// Each song's pages: a save that changes them holds the audio the playing song started with.
    song_uids: HashMap<SongId, Pages>,
    /// What the catalogs on their way to the audio thread replace, by its `rev`: a song that begins before they reach it
    /// keeps it (`catalogs_arrived`).
    replaced: HashMap<u32, (SongId, Pages)>,
    /// The live level and mute of each stem that differs from its song (`tracks.set_stem`, CORE-API 11,
    /// 2026-11-30): show state.
    stem_levels: BTreeMap<SongId, BTreeMap<StemId, (Db, bool)>>,
    next_uid: u32,
    /// Songs saved while they played, or as they began, still on the stem audio they started with, and the mirror sample
    /// before which they stay held (`song_audio`, `catalogs_arrived`, `release_held`).
    held: BTreeSet<SongId>,
    /// Songs whose stems name more buses than a page frame holds, already reported (`layout`): the server refuses such
    /// a song at `song.save`, so only a hand-edited library reaches here.
    buses_warned: BTreeSet<SongId>,
    held_until: u64,
    mirror: TransportMachine,
    mirror_catalog: Arc<Catalog>,
    mirror_t: u64,
    pending: BTreeMap<u64, PendingCmd>,
    next_seq: u64,
    /// The catalogs the mirror has taken, and the `go_next` press it already warned about (CORE-API 11, 2026-11-30).
    catalogs_applied: u64,
    alerted_press: Option<u64>,
    /// The setlist items the desk has heard about because they name an arrangement their song does not have, by
    /// (setlist, item) (CORE-API 11, 2026-11-30 player phase 5).
    alerted_items: BTreeSet<(String, String)>,
    predicted: BTreeSet<SongId>,
    /// The last cued song and the sample it starts at (its `from_section`): the transport pushes the ready song's id
    /// but not where it starts.
    cue_start: Option<(SongId, u64)>,
    relevant_sent: Option<RelevantSongs>,
    /// The song that plays, for the stem solos that follow it.
    solo_song: Option<SongId>,
    /// The pad (CORE-API 11, 2026-11-30): its settings, the key that follows the song and the WAVs it keeps decoded.
    pad: PadLoader,
    /// The spoken cues (CORE-API 11, 2026-11-30 player phase 5): their settings, the pack's words and the table the
    /// transport says them by.
    cue: CueLoader,
    /// The pad's key and problem as the last `EngineEvent::Pad` said.
    pad_face: Option<(Option<String>, Option<String>)>,
    last_push: Instant,
}

impl<B: AudioBackend> Control<B> {
    /// Sets everything up from the saved state and opens its device (a failure keeps the engine running and retries).
    pub(crate) fn new(config: EngineConfig, backend: B, parts: ControlParts) -> Result<Self, EngineError> {
        if config.block_frames as usize != BLOCK {
            return Err(EngineError::Thread(std::io::Error::other(format!(
                "engine block must be {BLOCK} frames, got {}",
                config.block_frames
            ))));
        }
        let registry = dsp::registry();
        let compiler = GraphCompiler::new(registry.clone());
        let (core_home_tx, core_home_rx) = std::sync::mpsc::channel();
        let state = config.state;
        let house_delay = state.patch.as_ref().map_or(0, |p| routing::house_delay_samples(p.house_delay_ms));
        let listen = dsp::limiter(&registry, wl_core::types::limits::LISTEN_CEILING_DB).map_err(|e| EngineError::Thread(std::io::Error::other(e.to_string())))?;
        let catalog = config.catalog.clone();
        let mut control = Control {
            backend,
            core: None,
            core_home_tx,
            core_home_rx,
            ctl_tx: parts.ctl_tx,
            to_audio: parts.to_audio,
            reports: parts.reports,
            snapshot: parts.snapshot,
            trash: parts.trash,
            meters: parts.meters,
            shared: parts.shared.clone(),
            status: parts.status,
            events: parts.events,
            reader: parts.reader,
            phones: parts.phones,
            registry,
            compiler,
            device: None,
            resolved: None,
            running: false,
            opened_once: false,
            retry_at: None,
            dev_info: None,
            patch: None,
            strip_specs: state.strips.clone(),
            fx_state: state.fx.clone(),
            musicians: BTreeMap::new(),
            slot_of: vec![None; MAX_MUSICIANS],
            next_gen: 1,
            ears_faded: state.ears_faded,
            groups: Vec::new(),
            solos: Vec::new(),
            library: config.library.clone(),
            catalog: catalog.clone(),
            catalogs_alive: vec![catalog.clone()],
            catalog_queue: VecDeque::new(),
            song_uids: HashMap::new(),
            replaced: HashMap::new(),
            stem_levels: BTreeMap::new(),
            next_uid: 1,
            held: BTreeSet::new(),
            buses_warned: BTreeSet::new(),
            held_until: 0,
            mirror: TransportMachine::new(catalog.clone(), BLOCK as u32),
            mirror_catalog: catalog.clone(),
            mirror_t: 0,
            pending: BTreeMap::new(),
            next_seq: 1,
            catalogs_applied: 0,
            alerted_press: None,
            alerted_items: BTreeSet::new(),
            predicted: BTreeSet::new(),
            cue_start: None,
            relevant_sent: None,
            solo_song: None,
            pad: PadLoader::new(&config.library)?,
            cue: CueLoader::new(&config.library),
            pad_face: None,
            last_push: Instant::now(),
        };
        for g in state.group_levels.keys() {
            control.group_index(g);
        }
        let songs = control.song_table(&catalog, catalog.songs.len());
        control.core = Some(Core::new(parts.core_q, parts.shared, parts.pool, catalog, songs, listen, house_delay, state.ears_faded));
        for kind in [FxKind::Reverb, FxKind::Delay] {
            let (flavor, params) = match kind {
                FxKind::Reverb => (reverb_name(control.fx_state.reverb.flavor), control.fx_state.reverb.params.clone()),
                FxKind::Delay => (delay_name(control.fx_state.delay.flavor), control.fx_state.delay.params.clone()),
            };
            match dsp::fx_module(&control.registry, kind, flavor, &params) {
                Ok(module) => control.push(ToAudio::FxModule { fx: kind as u8, module }),
                Err(e) => control.alert(AlertLevel::Danger, format!("the {} cannot run: {e}", dsp::fx_type(kind))),
            }
        }
        if let Some(patch) = state.patch.clone() {
            let _ = control.apply_patch(patch, false);
        }
        // The saved effect sends (CORE-API 11), for every input the engine has a channel for.
        for (&input, sends) in &state.fx_sends {
            if input >= 1 && input as usize <= MAX_IN {
                for kind in [FxKind::Reverb, FxKind::Delay] {
                    let gain = fx_send_gain(sends.get(kind));
                    control.push(ToAudio::FxSend { ch: (input - 1) as u8, fx: kind as u8, gain });
                }
            }
        }
        for m in &state.musicians {
            let safety = state.safety.for_musician(&m.id);
            let mix = state.mixes.get(&m.id).cloned().unwrap_or(Mix {
                sends: BTreeMap::new(),
                me: Vec::new(),
                master_db: None,
                tone: Tone::Natural,
                ceiling_db: safety.ceiling_db,
                buffer: BufferMode::Balanced,
            });
            if let Err(e) = control.add_musician(m.id.clone(), mix, safety) {
                control.alert(AlertLevel::Danger, format!("musician {}: {}", m.id, e.message));
            }
        }
        for (group, db) in &state.group_levels {
            let _ = control.set_group_level(GroupLevel { group: group.clone(), db: *db });
        }
        for (group, on) in &state.group_mutes {
            let _ = control.set_group_mute(GroupMute { group: group.clone(), on: *on });
        }
        // The saved pad settings, silent: `on` is never saved, so a restart starts with the pad off (CORE-API 11,
        // 2026-11-30).
        let pad = state.pad.clone();
        control.pad.set(Some(false), pad.pad_id, Some(pad.key), Some(pad.db), Some(pad.fade_ms));
        control.pad_follow();
        // The saved spoken cues (CORE-API 11, 2026-11-30 player phase 5): off unless a show turned them on; the pack's
        // words are read from the library folder here, and every alert about them is raised before the first state.
        let cues = state.player.cues.clone();
        control.cue.set(cues.on, cues.pack, cues.db);
        control.cue_refresh();
        if state.ears_faded {
            control.push(ToAudio::FadeAll);
        }
        control.refresh_devices();
        if let Some(device) = state.patch.as_ref().map(|p| p.device.clone()) {
            let _ = control.select_device(device);
        }
        Ok(control)
    }

    pub(crate) fn run(mut self, rx: Receiver<Ctl>) {
        loop {
            while let Ok(msg) = rx.try_recv() {
                if self.handle(msg) {
                    return;
                }
            }
            self.collect_core();
            self.sync_mirror();
            self.drain_trash();
            self.drain_meters();
            self.timers();
            std::thread::park_timeout(Duration::from_millis(20));
        }
    }

    fn handle(&mut self, msg: Ctl) -> bool {
        match msg {
            Ctl::Cmd(EngineCommand::Shutdown, reply) => {
                self.shutdown();
                let _ = reply.send(Ok(()));
                return true;
            }
            Ctl::Cmd(cmd, reply) => self.command(cmd, reply),
            Ctl::Fault(f) => self.fault(f),
            Ctl::Flush(done) => {
                self.flush();
                let _ = done.send(());
            }
            #[cfg(feature = "test-support")]
            Ctl::Hold(entered, release) => {
                let _ = entered.send(());
                let _ = release.recv();
            }
        }
        false
    }

    fn command(&mut self, cmd: EngineCommand, reply: oneshot::Sender<Reply>) {
        let result = match cmd {
            EngineCommand::Transport { cmd, by } => {
                self.transport_cmd(cmd, by, Some(reply));
                return;
            }
            EngineCommand::SelectDevice(d) => self.select_device(d),
            EngineCommand::SetPatch(vp) => self.apply_patch(vp.into_patch(), true),
            EngineCommand::SetHouseDelay { ms } => {
                if let Some(p) = self.patch.as_mut() {
                    p.house_delay_ms = ms;
                }
                self.push(ToAudio::HouseDelay { samples: routing::house_delay_samples(ms) });
                Ok(())
            }
            EngineCommand::SetStrip(s) => self.set_strip(s),
            EngineCommand::SetStripActivity(a) => self.set_strip_activity(a),
            EngineCommand::SetFx(f) => self.set_fx(f),
            EngineCommand::SetFxSend { input, fx, db } => self.set_fx_send(input, fx, db),
            EngineCommand::AddMusician { musician_id, mix, safety } => self.add_musician(musician_id, mix, safety),
            EngineCommand::RemoveMusician { musician_id } => self.remove_musician(&musician_id),
            EngineCommand::SetMix { musician_id, mix } => self.set_mix(&musician_id, mix),
            EngineCommand::SetSafety { musician_id, safety } => self.set_safety(&musician_id, safety),
            EngineCommand::PhoneJoined { musician_id } => self.phone_joined(&musician_id),
            EngineCommand::PhoneLeft { musician_id } => {
                if self.musicians.contains_key(&musician_id) { Ok(()) } else { Err(not_found(format!("no musician {musician_id}"))) }
            }
            EngineCommand::FadeAllEars => {
                self.ears_faded = true;
                self.push(ToAudio::FadeAll);
                Ok(())
            }
            EngineCommand::UnfadeAllEars => {
                self.ears_faded = false;
                self.push(ToAudio::Unfade);
                Ok(())
            }
            EngineCommand::SetGroupLevel(g) => self.set_group_level(g),
            EngineCommand::SetStemLevel { song_id, stem_id, db, mute } => self.set_stem_level(&song_id, &stem_id, db, mute),
            EngineCommand::ClearStemLevels { song_id } => self.clear_stem_levels(&song_id),
            EngineCommand::SetGroupMute(m) => self.set_group_mute(m),
            EngineCommand::SetPad { on, pad_id, key, db, fade_ms } => self.set_pad(on, pad_id, key, db, fade_ms),
            EngineCommand::SetCues { on, pack, db } => self.set_cues(on, pack, db),
            EngineCommand::Solo(s) => self.solo(s),
            EngineCommand::SetCatalog(c) => {
                self.set_catalog(c);
                Ok(())
            }
            EngineCommand::SetLibrary(path) => {
                self.library = path;
                self.pad.set_library(&self.library);
                self.cue.set_library(&self.library);
                self.resend_catalog();
                Ok(())
            }
            EngineCommand::Shutdown => Ok(()),
        };
        let _ = reply.send(result);
    }

    // ---- queues ----

    /// Hands a message to the audio thread; when no device runs, the core is here and applies it at once.
    fn push(&mut self, mut msg: ToAudio) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.to_audio.push(msg) {
                Ok(()) => break,
                Err(rtrb::PushError::Full(m)) => {
                    msg = m;
                    if let Some(core) = self.core.as_mut() {
                        core.drain();
                    } else if Instant::now() > deadline {
                        self.alert(AlertLevel::Danger, "the audio thread is not taking commands".into());
                        return;
                    } else {
                        std::thread::sleep(Duration::from_millis(1));
                        self.drain_trash();
                    }
                }
            }
        }
        if let Some(core) = self.core.as_mut() {
            core.drain();
        }
    }

    fn drain_trash(&mut self) {
        while let Ok(t) = self.trash.pop() {
            drop(t);
        }
    }

    fn collect_core(&mut self) {
        while let Ok(core) = self.core_home_rx.try_recv() {
            self.core = Some(core);
        }
    }

    /// Waits for the core to come back from the device callback. When it does not within 10 s (an ASIO `stop()`
    /// that hangs), the desk is alerted and the engine runs on without it: it comes home whenever the backend drops
    /// the callback (`collect_core`), and until then no device opens (`open`: reason `lost`, retried every 2 s).
    fn wait_core(&mut self) {
        self.collect_core();
        if self.core.is_none() {
            match self.core_home_rx.recv_timeout(CORE_BACK) {
                Ok(core) => self.core = Some(core),
                Err(_) => self.alert(
                    AlertLevel::Danger,
                    "the audio device did not stop within 10 s; Wedgeless retries it every 2 s".into(),
                ),
            }
        }
    }

    fn emit(&self, event: EngineEvent) {
        let _ = self.events.send(event);
    }

    fn alert(&self, level: AlertLevel, text: String) {
        self.emit(EngineEvent::Alert(Alert { level, text }));
    }

    // ---- sources, groups, gains ----

    fn group_index(&mut self, id: &str) -> Option<usize> {
        if let Some(i) = self.groups.iter().position(|g| g == id) {
            return Some(i);
        }
        if self.groups.len() >= MAX_GROUPS {
            return None;
        }
        self.groups.push(id.to_string());
        Some(self.groups.len() - 1)
    }

    fn source_index(&mut self, s: &Source) -> Option<usize> {
        match s {
            // A stem is the listen bus's (`solo.set`), never a mix's or a patch output's (CORE-API 11, 2026-11-30).
            Source::Stem(_) => None,
            Source::Input(n) => (*n >= 1 && (*n as usize) <= MAX_IN).then(|| *n as usize - 1),
            Source::Group(g) => self.group_index(g).map(|i| SRC_GROUP0 + i),
            Source::Click => Some(SRC_CLICK),
            Source::Guide => Some(SRC_GUIDE),
            Source::Fx(FxKind::Reverb) => Some(SRC_FX0),
            Source::Fx(FxKind::Delay) => Some(SRC_FX0 + 1),
            Source::House => Some(SRC_HOUSE),
            Source::Mix(_) | Source::Solo => None,
        }
    }

    fn input_stereo(&self, input: u32) -> bool {
        self.patch.as_ref().is_some_and(|p| p.inputs.iter().any(|i| i.input == input && i.stereo)) && (input as usize) < MAX_IN
    }

    fn patched(&self, input: u32) -> bool {
        self.patch.as_ref().is_some_and(|p| p.inputs.iter().any(|i| i.input == input)) && input >= 1 && input as usize <= MAX_IN
    }

    fn gains_for(&mut self, mix: &Mix, safety: &Safety) -> MixGains {
        let mut g = MixGains {
            send: [[0.0; 2]; MAX_SOURCES],
            master: mixer::master_gain(mix),
            tilt_db: mix.tone.tilt_db(),
            ceiling_db: mix.ceiling_db.min(safety.ceiling_db),
        };
        for (source, send) in &mix.sends {
            let Some(idx) = self.source_index(source) else { continue };
            let stereo = if idx < MAX_IN { self.input_stereo(idx as u32 + 1) } else { true };
            g.send[idx] = if stereo { balance(send) } else { mixer::send_gains(mix, source) };
        }
        g
    }

    fn push_all_gains(&mut self) {
        let list: Vec<(usize, u32, Mix, Safety)> =
            self.musicians.values().map(|m| (m.slot, m.epoch, m.mix.clone(), m.safety)).collect();
        for (slot, epoch, mix, safety) in list {
            let gains = self.gains_for(&mix, &safety);
            self.push(ToAudio::Gains { slot: slot as u8, epoch, gains: Box::new(gains) });
        }
    }

    // ---- patch, strips, effects ----

    fn routing_table(&mut self) -> Box<RoutingTable> {
        let mut t = RoutingTable { routes: Vec::new(), stereo: [true; MAX_SOURCES], in_used: [false; MAX_IN] };
        t.stereo[..MAX_IN].fill(false);
        let Some(patch) = self.patch.clone() else { return Box::new(t) };
        for input in &patch.inputs {
            let n = input.input as usize;
            if (1..=MAX_IN).contains(&n) {
                t.in_used[n - 1] = true;
                t.stereo[n - 1] = input.stereo && n < MAX_IN;
            }
        }
        let confirmed = routing::confirms(&patch);
        for o in &patch.outputs {
            if o.out == 0 || o.out as usize > MAX_OUT {
                continue;
            }
            let needs_confirm = matches!(o.source, Source::Click | Source::Guide | Source::Mix(_) | Source::Solo);
            let is_confirmed = confirmed.iter().any(|c| c.out == o.out && c.source == o.source);
            let src = match (o.kind, &o.source) {
                // ROUTING 2: never on a house output without a server-recorded confirm, whatever the patch says.
                (OutputKind::House, _) if needs_confirm && !is_confirmed => continue,
                (OutputKind::Listen, Source::Solo) | (OutputKind::House, Source::Solo) => RouteSrc::Listen,
                (OutputKind::Listen, _) => continue,
                (OutputKind::Monitor, Source::Mix(id)) | (OutputKind::House, Source::Mix(id)) => match self.musicians.get(id) {
                    Some(m) => RouteSrc::Mix { slot: m.slot as u8, epoch: m.epoch },
                    None => continue,
                },
                (OutputKind::Monitor, _) => continue,
                (OutputKind::House, Source::Group(g)) => match self.group_index(g) {
                    Some(i) => RouteSrc::Delayed(i as u8),
                    None => continue,
                },
                (OutputKind::House, Source::House) => RouteSrc::DelayedHouse,
                (OutputKind::House, s) => match self.source_index(s) {
                    Some(i) => RouteSrc::Source(i as u16),
                    None => continue,
                },
            };
            t.routes.push(OutRoute { ch: (o.out - 1) as u16, stereo: o.stereo, src, ramp: None });
        }
        Box::new(t)
    }

    /// The routing table to the audio thread. A mix on an output is heard without a phone (a wired monitor): the audio
    /// thread gives each newly patched output its safe start and fade-in when the table arrives, whatever the phone
    /// does (`Core::patched`; CORE-API 8 and 11, ROUTING 2; review 13, finding 2).
    fn push_routing(&mut self) {
        let t = self.routing_table();
        self.push(ToAudio::Routing(t));
    }

    fn apply_patch(&mut self, patch: Patch, open_device: bool) -> Reply {
        let old: Vec<(u32, bool)> = self.patch.as_ref().map(|p| p.inputs.iter().map(|i| (i.input, i.stereo)).collect()).unwrap_or_default();
        let new: Vec<(u32, bool)> = patch.inputs.iter().map(|i| (i.input, i.stereo)).collect();
        let device_changed = self.device.as_ref() != Some(&patch.device);
        let delay = routing::house_delay_samples(patch.house_delay_ms);
        let device = patch.device.clone();
        self.patch = Some(patch);
        for &(input, _) in &old {
            if !new.iter().any(|&(i, _)| i == input) && input >= 1 && input as usize <= MAX_IN {
                self.push(ToAudio::Strip { ch: (input - 1) as u8, chain: None });
            }
        }
        for &(input, stereo) in &new {
            if !old.contains(&(input, stereo)) {
                self.rebuild_strip(input, stereo);
            }
        }
        self.push_routing();
        self.push(ToAudio::HouseDelay { samples: delay });
        self.push_all_gains();
        if open_device && device_changed {
            return self.select_device(device);
        }
        Ok(())
    }

    fn rebuild_strip(&mut self, input: u32, stereo: bool) {
        if input == 0 || input as usize > MAX_IN {
            return;
        }
        let ch = input as usize - 1;
        let spec = self.strip_specs.entry(input).or_insert_with(|| dsp::default_strip(input)).clone();
        match dsp::compile_strip(&self.compiler, &spec, ch, stereo && (input as usize) < MAX_IN) {
            Ok(chain) => self.push(ToAudio::Strip { ch: ch as u8, chain: Some(chain) }),
            Err(e) => {
                self.alert(AlertLevel::Danger, format!("input {input}: its strip cannot run ({e}); the input passes unprocessed"));
                self.push(ToAudio::Strip { ch: ch as u8, chain: None });
            }
        }
    }

    fn set_strip(&mut self, s: StripSet) -> Reply {
        if !self.patched(s.input) {
            return Err(not_found(format!("no input {}", s.input)));
        }
        let spec = self.strip_specs.entry(s.input).or_insert_with(|| dsp::default_strip(s.input));
        let (module, mspec) = dsp::module_index(spec, &s.module_id).ok_or_else(|| not_found(format!("no module {}", s.module_id)))?;
        let infos = self.compiler.type_params(&mspec.type_id).map_err(|e| not_found(e.to_string()))?;
        let param = infos.iter().position(|p| p.name == s.param).ok_or_else(|| not_found(format!("no param {}", s.param)))?;
        let info = infos[param];
        let value = dsp::param_value(&info, &s.value)
            .map_err(|code| Rejection::new(code, format!("{} must be within {}..{}", s.param, info.min, info.max)))?;
        if let Some(m) = dsp::module_mut(spec, &s.module_id) {
            m.params.insert(s.param.clone(), ParamValue::Number(value as f64));
        }
        self.push(ToAudio::StripParam { ch: (s.input - 1) as u8, module: module as u16, param: param as u16, value });
        Ok(())
    }

    fn set_strip_activity(&mut self, a: StripActivity) -> Reply {
        if !self.patched(a.input) {
            return Err(not_found(format!("no input {}", a.input)));
        }
        let spec = self.strip_specs.entry(a.input).or_insert_with(|| dsp::default_strip(a.input));
        let (module, mspec) = dsp::module_index(spec, &a.module_id).ok_or_else(|| not_found(format!("no module {}", a.module_id)))?;
        let target = if a.on { Activity::Active } else { Activity::Bypassed };
        if mspec.activity == target {
            return Ok(());
        }
        let was_off = mspec.activity == Activity::Off;
        if let Some(m) = dsp::module_mut(spec, &a.module_id) {
            m.activity = target;
        }
        if was_off {
            let stereo = self.input_stereo(a.input);
            self.rebuild_strip(a.input, stereo);
        } else {
            self.push(ToAudio::StripBypass { ch: (a.input - 1) as u8, module: module as u16, bypass: !a.on });
        }
        Ok(())
    }

    fn set_fx(&mut self, f: FxSet) -> Reply {
        let k = f.fx as u8;
        if f.param == "flavor" {
            let ParamValue::Text(name) = &f.value else {
                return Err(Rejection::new(ErrorCode::OutOfRange, "flavor must be a name"));
            };
            let params = match f.fx {
                FxKind::Reverb => self.fx_state.reverb.params.clone(),
                FxKind::Delay => self.fx_state.delay.params.clone(),
            };
            let module = dsp::fx_module(&self.registry, f.fx, name, &params).map_err(dsp_rejection)?;
            match (f.fx, name.as_str()) {
                (FxKind::Reverb, "room") => self.fx_state.reverb.flavor = ReverbFlavor::Room,
                (FxKind::Reverb, "hall") => self.fx_state.reverb.flavor = ReverbFlavor::Hall,
                (FxKind::Reverb, "plate") => self.fx_state.reverb.flavor = ReverbFlavor::Plate,
                (FxKind::Delay, "clean") => self.fx_state.delay.flavor = DelayFlavor::Clean,
                (FxKind::Delay, "tape") => self.fx_state.delay.flavor = DelayFlavor::Tape,
                _ => return Err(Rejection::new(ErrorCode::OutOfRange, format!("unknown flavor {name}"))),
            }
            self.push(ToAudio::FxModule { fx: k, module });
            return Ok(());
        }
        let probe = self.registry.create(dsp::fx_type(f.fx)).map_err(dsp_rejection)?;
        let index = dsp::param_index(probe.as_ref(), &f.param).ok_or_else(|| not_found(format!("no param {}", f.param)))?;
        let info = probe.params()[index];
        let value = dsp::param_value(&info, &f.value)
            .map_err(|code| Rejection::new(code, format!("{} must be within {}..{}", f.param, info.min, info.max)))?;
        let params = match f.fx {
            FxKind::Reverb => &mut self.fx_state.reverb.params,
            FxKind::Delay => &mut self.fx_state.delay.params,
        };
        params.insert(f.param.clone(), ParamValue::Number(value as f64));
        self.push(ToAudio::FxParam { fx: k, index: index as u16, value });
        Ok(())
    }

    fn set_fx_send(&mut self, input: u32, fx: FxKind, db: Db) -> Reply {
        if !self.patched(input) {
            return Err(not_found(format!("no input {input}")));
        }
        self.push(ToAudio::FxSend { ch: (input - 1) as u8, fx: fx as u8, gain: fx_send_gain(db) });
        Ok(())
    }

    fn set_group_level(&mut self, g: GroupLevel) -> Reply {
        let idx = self
            .group_index(&g.group)
            .ok_or_else(|| Rejection::new(ErrorCode::OutOfRange, format!("at most {MAX_GROUPS} groups")))?;
        let gain = g.db.filter(|d| d.is_finite()).map_or(0.0, |d| db_to_gain(d.min(GROUP_LEVEL_MAX_DB)));
        self.push(ToAudio::GroupLevel { group: idx as u8, gain });
        Ok(())
    }

    fn set_group_mute(&mut self, m: GroupMute) -> Reply {
        let idx = self
            .group_index(&m.group)
            .ok_or_else(|| Rejection::new(ErrorCode::OutOfRange, format!("at most {MAX_GROUPS} groups")))?;
        self.push(ToAudio::GroupMute { group: idx as u8, on: m.on });
        Ok(())
    }

    /// `pad.set` (CORE-API 11, 2026-11-30): the settings the server resolved, then the key that plays now.
    fn set_pad(&mut self, on: bool, pad_id: Option<String>, key: String, db: Db, fade_ms: u32) -> Reply {
        self.pad.set(Some(on), pad_id, Some(key), Some(db), Some(fade_ms));
        self.pad_follow();
        Ok(())
    }

    /// `settings.player.cues` (CORE-API 11, 2026-11-30 player phase 5): the level, the pack and the words it speaks,
    /// read here and handed to the audio thread; a pack that is missing or has no word says so once.
    fn set_cues(&mut self, on: bool, pack: Option<String>, db: Db) -> Reply {
        self.cue.set(on, pack, db);
        self.cue_refresh();
        Ok(())
    }

    /// Builds the words for the catalog in use and hands the audio thread what changed; the alerts a missing word or
    /// pack raises go to the engineer (CORE-API 11, 2026-11-30 player phase 5).
    fn cue_refresh(&mut self) {
        let (msg, alerts) = self.cue.refresh(&self.catalog);
        for text in alerts {
            self.alert(AlertLevel::Warn, text);
        }
        if let Some(msg) = msg {
            // The mirror says the same words the audio thread does (it is fed the same commands and catalogs).
            drop(self.mirror.set_cue_words(msg.words.clone()));
            self.push(ToAudio::Cue(msg));
        }
    }

    /// The pad's key follows the song (CORE-API 11, 2026-11-30): the playing song's, else the ready one's, else a key of
    /// its own; the next item's key is decoded while this one plays. Hands the audio thread the voice it plays and
    /// pushes `EngineEvent::Pad` when the key or a problem changed.
    fn pad_follow(&mut self) {
        let info = self.mirror.info();
        let key_of = |cat: &Catalog, id: &str| cat.song_by_id(id).and_then(|s| s.song.key.clone());
        let song_key = info.song_id.as_deref().and_then(|id| key_of(&self.mirror_catalog, id));
        let next = info
            .setlist_id
            .as_deref()
            .and_then(|id| self.mirror_catalog.setlist(id))
            .and_then(|list| info.index.and_then(|i| list.items.get(i as usize + 1)))
            .and_then(|item| key_of(&self.mirror_catalog, &item.song_id));
        self.pad.follow(song_key.as_deref(), next.as_deref());
        let group = self.group_index(PAD_GROUP).map(|i| i as u8);
        if let Some(msg) = self.pad.message(group) {
            self.push(ToAudio::Pad(msg));
        }
        let face = self.pad.face();
        if self.pad_face.as_ref() != Some(&face) {
            self.pad_face = Some(face.clone());
            self.emit(EngineEvent::Pad(PadLive { now_key: face.0, problem: face.1 }));
        }
    }

    /// `tracks.set_stem` (CORE-API 11, 2026-11-30): one stem's level and mute, before its group, so the ears and the
    /// house change alike. A stem past the page's channels plays at its saved level: `out_of_range`.
    fn set_stem_level(&mut self, song_id: &str, stem_id: &str, db: Db, mute: bool) -> Reply {
        let song =
            self.catalog.song_by_id(song_id).map(|s| s.song.clone()).ok_or_else(|| not_found(format!("no song {song_id:?}")))?;
        if !song.stems.iter().any(|s| s.id == stem_id) {
            return Err(not_found(format!("no stem {stem_id:?} in {song_id:?}")));
        }
        // A song that plays held (`song_audio`) is set through the parts it plays; a stem a save brought in meanwhile,
        // and every other song, through the pages it will have.
        let held = self.song_uids.get(&song.id).filter(|pages| pages.song.stems.iter().any(|s| s.id == stem_id));
        let playing = held.filter(|_| self.sounding().contains(&song.id));
        let ids = match playing {
            Some(pages) => pages.ids.clone(),
            None => self.layout(&song, &self.library.join("songs").join(&song.id).join("stems")).ids,
        };
        if !ids.iter().flatten().any(|id| id == stem_id) {
            return Err(Rejection::new(
                ErrorCode::OutOfRange,
                format!("{stem_id:?} is past the song's 64 stem channels: it plays at its saved level"),
            ));
        }
        let own = song.stems.iter().any(|s| s.id == stem_id && (Some(s.default_db), s.mute) == (db, mute));
        if own {
            // The song's own level again is no live level: the next save of the song is heard.
            if let Some(levels) = self.stem_levels.get_mut(&song.id) {
                levels.remove(stem_id);
            }
            self.let_go(&song.id, stem_id, db, mute);
        } else {
            self.stem_levels.entry(song.id.clone()).or_default().insert(stem_id.to_string(), (db, mute));
        }
        self.resend_catalog();
        Ok(())
    }

    /// A stem's live level is let go: in a song that plays held (`song_audio`) it plays on at this level; any other song
    /// has it already.
    fn let_go(&mut self, song_id: &str, stem_id: &str, db: Db, mute: bool) {
        // What a catalog on its way replaces may be what plays.
        let replaced = self.replaced.values_mut().filter(|(id, _)| id == song_id).map(|(_, pages)| pages);
        for pages in self.song_uids.get_mut(song_id).into_iter().chain(replaced) {
            let Some(stem) = pages.song.stems.iter_mut().find(|s| s.id == stem_id) else { continue };
            match db {
                Some(db) => (stem.default_db, stem.mute) = (db, mute),
                None => stem.mute = true,
            }
        }
    }

    /// `tracks.reset_stems` (and a `tracks.keep_stems` the song now holds): back to the song's own levels and mutes. In a
    /// song that plays held (`song_audio`) the stems let go take the levels saved now, so a kept mute stays a mute; one
    /// the saved song no longer has keeps its live level, so nothing comes back louder.
    fn clear_stem_levels(&mut self, song_id: &str) -> Reply {
        let Some(saved) = self.catalog.song_by_id(song_id).map(|s| s.song.clone()) else {
            return Err(not_found(format!("no song {song_id:?}")));
        };
        if let Some(cleared) = self.stem_levels.remove(song_id) {
            for (stem_id, live) in cleared {
                let own = saved.stems.iter().find(|s| s.id == stem_id).map(|s| (Some(s.default_db), s.mute));
                let (db, mute) = own.unwrap_or(live);
                self.let_go(song_id, &stem_id, db, mute);
            }
            self.resend_catalog();
        }
        Ok(())
    }

    fn solo(&mut self, s: SoloSet) -> Reply {
        match &s.source {
            Source::Solo => {
                return Err(Rejection::new(ErrorCode::UnknownSource, format!("{} cannot be soloed", s.source)));
            }
            // A stem of the playing song is heard on the listen bus only, before its level (CORE-API 11, 2026-11-30).
            Source::Stem(id) => {
                // A stem solo is one song's, never one mix's view of it.
                if s.musician_id.is_some() {
                    return Err(Rejection::new(ErrorCode::BadMessage, "a stem takes no musician_id"));
                }
                if s.on && self.stem_solo_target(id).is_none() {
                    return Err(not_found(format!("no stem {id:?} in the song that plays")));
                }
            }
            // A musician's whole mix (CORE-API 11): it has no per-musician view, so `musician_id` is not used.
            Source::Mix(id) if !self.musicians.contains_key(id) => return Err(not_found(format!("no musician {id}"))),
            // The house sum, likewise (CORE-API 11, 2026-11-27 wave 2).
            Source::House if s.musician_id.is_some() => {
                return Err(Rejection::new(ErrorCode::BadMessage, "house takes no musician_id"));
            }
            _ => {}
        }
        if let Some(id) = &s.musician_id {
            if !self.musicians.contains_key(id) {
                return Err(not_found(format!("no musician {id}")));
            }
        }
        let who = if matches!(s.source, Source::Mix(_)) { None } else { s.musician_id.clone() };
        let key = (s.source.clone(), who);
        if s.on {
            if !self.solos.contains(&key) {
                if self.solos.len() >= MAX_SOLOS {
                    return Err(Rejection::new(ErrorCode::OutOfRange, format!("at most {MAX_SOLOS} solos")));
                }
                self.solos.push(key);
            }
        } else {
            self.solos.retain(|k| k != &key);
        }
        self.push_solos();
        Ok(())
    }

    /// The uid and part of a stem of the song that plays, if that song has it (CORE-API 11, 2026-11-30).
    fn stem_solo_target(&self, stem_id: &str) -> Option<(u32, u16)> {
        let info = self.mirror.info();
        let song_id = info.song_id.filter(|_| info.state != TransportState::Stopped)?;
        let pages = self.song_uids.get(&song_id)?;
        let part = pages.ids.iter().position(|id| id.as_deref() == Some(stem_id))?;
        Some((pages.uid, part as u16))
    }

    fn push_solos(&mut self) {
        let mut t = SoloTable::new();
        for (src, who) in self.solos.clone() {
            if let Source::Stem(id) = &src {
                // The song may have moved on: a stem solo follows the song that plays, and is let go with it.
                let Some((uid, part)) = self.stem_solo_target(id) else { continue };
                let _ = t.try_push(Solo { src: SRC_STEM as u16, slot: None, whole_mix: false, stem: Some((uid, part)) });
                continue;
            }
            if let Source::Mix(id) = &src {
                if let Some(m) = self.musicians.get(id) {
                    let _ = t.try_push(Solo { src: 0, slot: Some((m.slot as u8, m.epoch)), whole_mix: true, stem: None });
                }
                continue;
            }
            let Some(idx) = self.source_index(&src) else { continue };
            let slot = match &who {
                None => None,
                Some(id) => match self.musicians.get(id) {
                    Some(m) => Some((m.slot as u8, m.epoch)),
                    None => continue,
                },
            };
            let _ = t.try_push(Solo { src: idx as u16, slot, whole_mix: false, stem: None });
        }
        self.push(ToAudio::Solos(Box::new(t)));
    }

    // ---- musicians ----

    fn add_musician(&mut self, id: MusicianId, mix: Mix, safety: Safety) -> Reply {
        if self.musicians.contains_key(&id) {
            self.set_safety(&id, safety)?;
            return self.set_mix(&id, mix);
        }
        let slot = self
            .slot_of
            .iter()
            .position(Option::is_none)
            .ok_or_else(|| Rejection::new(ErrorCode::OutOfRange, format!("at most {MAX_MUSICIANS} musicians")))?;
        let epoch = self.next_gen;
        self.next_gen += 1;
        let gains = self.gains_for(&mix, &safety);
        let eq = dsp::phone_eq(&self.registry, gains.tilt_db).map_err(dsp_rejection)?;
        let lim = dsp::limiter(&self.registry, ceiling(&gains, &safety)).map_err(dsp_rejection)?;
        let mon_lim = dsp::limiter(&self.registry, ceiling(&gains, &safety)).map_err(dsp_rejection)?;
        let bus = Bus::new(epoch, gains, safety, self.ears_faded, eq, [lim, mon_lim]);
        self.slot_of[slot] = Some(id.clone());
        self.phones.set_slot(slot, Some((id.clone(), epoch)));
        self.musicians.insert(id, Musician { slot, epoch, mix, safety, joined_once: false });
        self.push(ToAudio::AddBus { slot: slot as u8, bus });
        self.push_routing();
        Ok(())
    }

    fn remove_musician(&mut self, id: &str) -> Reply {
        let m = self.musicians.remove(id).ok_or_else(|| not_found(format!("no musician {id}")))?;
        self.slot_of[m.slot] = None;
        self.phones.set_slot(m.slot, None);
        self.push(ToAudio::RemoveBus { slot: m.slot as u8 });
        self.push_routing();
        let before = self.solos.len();
        self.solos.retain(|(src, who)| who.as_deref() != Some(id) && *src != Source::Mix(id.to_string()));
        if self.solos.len() != before {
            self.push_solos();
        }
        Ok(())
    }

    fn set_mix(&mut self, id: &str, mix: Mix) -> Reply {
        let m = self.musicians.get_mut(id).ok_or_else(|| not_found(format!("no musician {id}")))?;
        m.mix = mix.clone();
        let (slot, epoch, safety) = (m.slot, m.epoch, m.safety);
        let gains = self.gains_for(&mix, &safety);
        self.push(ToAudio::Gains { slot: slot as u8, epoch, gains: Box::new(gains) });
        Ok(())
    }

    fn set_safety(&mut self, id: &str, safety: Safety) -> Reply {
        let m = self.musicians.get_mut(id).ok_or_else(|| not_found(format!("no musician {id}")))?;
        m.safety = safety;
        let (slot, epoch, mix) = (m.slot, m.epoch, m.mix.clone());
        self.push(ToAudio::Safety { slot: slot as u8, epoch, safety });
        let gains = self.gains_for(&mix, &safety);
        self.push(ToAudio::Gains { slot: slot as u8, epoch, gains: Box::new(gains) });
        Ok(())
    }

    /// Safe start for this musician's phone stream only; a monitor output playing the mix keeps its level (CORE-API 8
    /// and 11).
    fn phone_joined(&mut self, id: &str) -> Reply {
        let m = self.musicians.get_mut(id).ok_or_else(|| not_found(format!("no musician {id}")))?;
        let trigger = if m.joined_once { wl_core::safety::EnvelopeTrigger::Reconnect } else { wl_core::safety::EnvelopeTrigger::Join };
        m.joined_once = true;
        let (slot, epoch) = (m.slot as u8, m.epoch);
        self.push(ToAudio::Trigger { slot, epoch, path: Listener::Phone, trigger });
        Ok(())
    }

    // ---- catalog and stems ----

    /// The engine's catalog: the new one, plus every song audio comes from that the new catalog dropped (it plays on to
    /// its end, CORE-API; keeping it in the catalog keeps every song key unambiguous).
    fn set_catalog(&mut self, new: Arc<Catalog>) {
        let mut cat = (*new).clone();
        let own = cat.songs.len();
        // A song audio comes from that the new catalog dropped plays on from this one (CORE-API 11, 2026-11-30): its run
        // never lands on another song's key.
        for id in self.sounding() {
            if cat.song_key(&id).is_none() {
                if let Some(entry) = self.catalog.song_by_id(&id).cloned() {
                    cat.songs.push(entry);
                }
            }
        }
        let cat = Arc::new(cat);
        let table = self.song_table(&cat, own);
        self.catalog = cat.clone();
        self.catalogs_alive.push(cat.clone());
        self.catalog_queue.push_back((cat.clone(), own));
        self.push(ToAudio::Catalog { catalog: cat, songs: table, own });
        // The words the transport says are the new catalog's, by its song and section order (CORE-API 11, 2026-11-30
        // player phase 5): swapped in with it, at the same block boundary.
        self.cue_refresh();
        self.update_relevant();
    }

    /// Builds the song table of the catalog in use again: its stems' audio, levels or folder changed.
    fn resend_catalog(&mut self) {
        let catalog = self.catalog.clone();
        self.set_catalog(catalog);
    }

    /// The songs audio comes from, in every state (CORE-API 11, 2026-11-30): the playing one and the outgoing one of a
    /// transition, which a stopped transport or a click may have left behind. Never the ready song: it has not started.
    fn sounding(&self) -> Vec<SongId> {
        self.mirror.sounding().cloned().collect()
    }

    fn song_table(&mut self, cat: &Catalog, own: usize) -> Box<SongTable> {
        let mut used = self.sounding();
        // A start that waits for its audio has not sounded: it starts what was saved, so it does not hold the audio it
        // waited for. A deleted song does, should its start begin before the audio thread has this catalog (CORE-API
        // 11, 2026-11-30).
        let waiting = self.mirror.waiting().filter(|id| cat.song_key(id).is_some_and(|key| (key.0 as usize) < own));
        if let Some(i) = waiting.and_then(|id| used.iter().position(|song| song == id)) {
            used.remove(i);
        }
        let songs = cat.songs.iter().map(|s| self.song_audio(&s.song, &used)).collect();
        Box::new(SongTable { songs })
    }

    /// A song's stem audio. A song that audio comes from (the playing one and the outgoing one of a transition,
    /// CORE-API 11, 2026-11-30) keeps the audio (and uid) it started with when a save changed it, or a re-import
    /// brought new audio in: a new uid has no pages loaded at the playhead and would play as silence until the reader
    /// caught up (playback never stops; review 13, finding 4). `release_held` gives it the new audio once it stopped.
    /// A save that only changes levels, mutes, pans, groups, names or titles keeps the same pages, so nothing is
    /// loaded again (CORE-API 11, 2026-11-30); `tracks.set_stem` writes the live levels of the song that plays,
    /// through the same table, held or not.
    fn song_audio(&mut self, song: &Song, used: &[SongId]) -> SongAudio {
        let dir = self.library.join("songs").join(&song.id).join("stems");
        let layout = self.layout(song, &dir);
        let key = layout.key(song, &dir);
        if used.contains(&song.id) {
            // The audio it started with, when its pages or its own level and mute changed: a save never moves the
            // pages or the ears of a song that plays.
            let stale = self.song_uids.get(&song.id).is_some_and(|pages| pages.key != key || pages.song != *song);
            if stale {
                if let Some(audio) = self.held_audio(&song.id) {
                    self.held.insert(song.id.clone());
                    self.held_until = self.mirror_t + HOLD_TAIL;
                    return audio;
                }
            }
        }
        self.stem_audio(song, layout, key)
    }

    /// The audio a song that plays started with, each stem at its live level, else the level it started at: a save
    /// neither brings a muted stem back nor makes `tracks.set_stem` deaf.
    fn held_audio(&self, song_id: &str) -> Option<SongAudio> {
        let pages = self.song_uids.get(song_id)?;
        let before = &pages.song;
        let live = self.stem_levels.get(song_id);
        let mut parts = pages.parts.clone();
        for (part, id) in parts.iter_mut().zip(&pages.ids) {
            let Some(id) = id else { continue };
            let own = || before.stems.iter().find(|s| s.id == *id).map(|s| (Some(s.default_db), s.mute));
            if let Some((db, mute)) = live.and_then(|l| l.get(id)).copied().or_else(own) {
                let gain = [level_gain(db, mute); 2];
                (part.gain, part.target_gain) = (gain, gain);
            }
        }
        Some(SongAudio { uid: pages.uid, rev: pages.rev, length: before.length_samples, width: pages.width, parts })
    }

    /// The audio thread has every catalog. The songs that began before the one that changes them got there play on what
    /// they began with (`kept`), so they are held as if the save had come while they play; what nothing plays from any
    /// more is let go (CORE-API 11, 2026-11-30).
    fn catalogs_arrived(&mut self, kept: &[u32]) {
        for rev in kept {
            let Some((id, pages)) = self.replaced.remove(rev) else { continue };
            let _ = self.reader.send(ReaderMsg::Heads(pages.uid, pages.heads.clone()));
            self.set_pages(&id, pages);
            self.held.insert(id);
            self.held_until = self.mirror_t + HOLD_TAIL;
        }
        for (id, old) in std::mem::take(&mut self.replaced).into_values() {
            if self.song_uids.get(&id).is_none_or(|pages| pages.uid != old.uid) {
                let _ = self.reader.send(ReaderMsg::Forget(old.uid));
            }
        }
        if !kept.is_empty() {
            // With the live levels set meanwhile.
            self.resend_catalog();
        }
    }

    /// Once no held song has played for `HOLD_TAIL`, the song table is built again so a saved change plays from the
    /// next play.
    fn release_held(&mut self) {
        if self.held.is_empty() {
            return;
        }
        if self.sounding().iter().any(|id| self.held.contains(id)) {
            self.held_until = self.mirror_t + HOLD_TAIL;
            return;
        }
        if self.mirror_t < self.held_until {
            return;
        }
        self.held.clear();
        self.resend_catalog();
    }

    /// A song's pages, laid out (CORE-API 11, 2026-11-30): the stems that `tracks.set_stem` can set fill the frame's
    /// channels, each with its own level, pan and mute; the stems past them are premixed into one stereo rest bus per
    /// target, at their saved level, pan and mute.
    fn layout(&mut self, song: &Song, dir: &Path) -> Layout {
        // Every stem that plays, in song order: its target and its channels.
        let mut play: Vec<(&Stem, BusTarget, usize)> = Vec::new();
        let mut targets: Vec<BusTarget> = Vec::new();
        for stem in &song.stems {
            let target = match stem.role {
                Some(StemRole::Click) => Some(BusTarget::Click),
                Some(StemRole::Guide) => Some(BusTarget::Guide),
                // A stem with `house: false` (and every unrecognised name) plays in the group's ears only: CORE-API 11,
                // 2026-11-30.
                Some(_) => stem.group.as_ref().and_then(|g| self.group_index(g)).map(|i| match stem.house {
                    true => BusTarget::GroupHouse(i as u8),
                    false => BusTarget::Group(i as u8),
                }),
                None => None,
            };
            let Some(target) = target else { continue };
            // A song that names more buses than a page frame holds (a group's ears and its house are one each, plus
            // click and guide) is refused at `song.save`; a catalog that got here anyway says so once, rather than
            // dropping stems in silence.
            if !targets.contains(&target) {
                if targets.len() >= MAX_SONG_BUSES {
                    if self.buses_warned.insert(song.id.clone()) {
                        let text = format!(
                            "song {:?} names more than {MAX_SONG_BUSES} stem buses: some stems cannot play",
                            song.title
                        );
                        self.alert(AlertLevel::Danger, text);
                    }
                    continue;
                }
                targets.push(target);
            }
            play.push((stem, target, stem.channels.max(1) as usize));
        }
        let n = play.len();
        // The longest prefix of stems that fits a page beside one stereo rest bus per target of the stems after it.
        let mut suffix = vec![0usize; n + 1];
        let mut seen = [false; MAX_SONG_BUSES];
        for i in (0..n).rev() {
            let t = targets.iter().position(|t| *t == play[i].1).unwrap_or(MAX_SONG_BUSES - 1);
            seen[t] = true;
            suffix[i] = seen.iter().filter(|s| **s).count();
        }
        let (mut used, mut split) = (0usize, 0usize);
        for (k, &(_, _, channels)) in play.iter().enumerate() {
            if used + channels + 2 * suffix[k + 1] > MAX_WIDTH {
                break;
            }
            used += channels;
            split = k + 1;
        }
        let levels = self.stem_levels.get(&song.id).cloned().unwrap_or_default();
        let mut stems = Vec::with_capacity(n);
        let mut parts = Vec::with_capacity(n);
        let mut ids: Vec<Option<StemId>> = Vec::with_capacity(n);
        let mut channel = 0usize;
        for &(stem, target, channels) in &play[..split] {
            let (db, mute) = levels.get(&stem.id).copied().unwrap_or((Some(stem.default_db), stem.mute));
            let level = level_gain(db, mute);
            let gain = [level, level];
            stems.push(StemSrc {
                path: dir.join(&stem.file),
                stamp: Stamp::of(&dir.join(&stem.file)),
                channels,
                channel,
                premixed: false,
                db: db.filter(|d| d.is_finite()).unwrap_or(f32::NEG_INFINITY),
                pan: stem.pan,
                mute,
            });
            parts.push(StemPart {
                channel: channel as u16,
                channels: channels as u8,
                target,
                live: true,
                pan: pan_law(stem.pan, channels),
                gain,
                target_gain: gain,
                step: [0.0; 2],
                left: 0,
            });
            ids.push(Some(stem.id.clone()));
            channel += channels;
        }
        let mut rest: Vec<(BusTarget, usize)> = Vec::new();
        for &(stem, target, channels) in &play[split..] {
            let at = match rest.iter().position(|(t, _)| *t == target) {
                Some(i) => rest[i].1,
                None => {
                    let at = channel;
                    channel += 2;
                    rest.push((target, at));
                    parts.push(StemPart {
                        channel: at as u16,
                        channels: 2,
                        target,
                        live: false,
                        pan: [1.0; 2],
                        gain: [1.0; 2],
                        target_gain: [1.0; 2],
                        step: [0.0; 2],
                        left: 0,
                    });
                    ids.push(None);
                    at
                }
            };
            stems.push(StemSrc {
                path: dir.join(&stem.file),
                stamp: Stamp::of(&dir.join(&stem.file)),
                channels,
                channel: at,
                premixed: true,
                db: stem.default_db,
                pan: stem.pan,
                mute: stem.mute,
            });
        }
        Layout { width: channel, stems, parts, ids }
    }

    fn stem_audio(&mut self, song: &Song, layout: Layout, key: PageKey) -> SongAudio {
        let Layout { width: frame_width, stems, parts, ids } = layout;
        let width = frame_width as u16;
        let heads = heads_of(song);
        let (uid, rev) = match self.song_uids.get_mut(&song.id).filter(|pages| pages.key == key) {
            Some(pages) if pages.song == *song => {
                (pages.width, pages.parts, pages.ids) = (width, parts.clone(), ids);
                (pages.uid, pages.rev)
            }
            Some(pages) => {
                // The pages are the same: only levels, mutes, pans, groups, names, titles or arrangements changed, so
                // no page is loaded again; new arrangement block heads are asked for on the same uid (CORE-API 11,
                // 2026-11-30 player phase 5).
                let uid = pages.uid;
                if pages.heads != heads {
                    let _ = self.reader.send(ReaderMsg::Heads(uid, heads.clone()));
                }
                let rev = self.next_uid;
                self.next_uid += 1;
                self.set_pages(&song.id, Pages { key, song: song.clone(), uid, rev, heads, width, parts: parts.clone(), ids });
                (uid, rev)
            }
            None => {
                let uid = self.next_uid;
                self.next_uid += 1;
                let src = SongSrc { length: song.length_samples, width: frame_width, starts: heads.clone(), stems };
                let _ = self.reader.send(ReaderMsg::Song(uid, Arc::new(src)));
                self.set_pages(&song.id, Pages { key, song: song.clone(), uid, rev: uid, heads, width, parts: parts.clone(), ids });
                (uid, uid)
            }
        };
        SongAudio { uid, rev, length: song.length_samples, width, parts }
    }

    /// A song has new pages, or the same ones for another saved song; those before stay until the audio thread has them.
    fn set_pages(&mut self, song_id: &SongId, pages: Pages) {
        if let Some(old) = self.song_uids.insert(song_id.clone(), pages) {
            self.replaced.insert(old.rev, (song_id.clone(), old));
        }
    }

    /// Songs whose pages the reader keeps beyond the playheads' read-ahead (CORE-API 11, 2026-11-30): the next
    /// setlist item(s) with the sample each starts at, then the songs a queued command may play.
    fn update_relevant(&mut self) {
        let info = self.mirror.info();
        let playing = info.song_id.clone().filter(|_| info.state != TransportState::Stopped);
        let list = info.setlist_id.as_ref().and_then(|id| self.catalog.setlist(id)).cloned();
        let item = |index: Option<usize>| list.as_ref().and_then(|l| index.and_then(|i| l.items.get(i)));
        let mut next: Vec<(SongId, u64)> = Vec::new();
        // A start still to sound, from where it plays, whatever section it names: it waits for these pages, or keeps them
        // through its count-in (CORE-API 11, 2026-11-30).
        if let Some((song_id, start)) = self.mirror.start_ahead() {
            add_next(&mut next, song_id, start);
        }
        // A ready song is what play starts: the cued song at its section, else the ready item at its own start.
        if playing.is_none() {
            if let Some(song_id) = &info.song_id {
                let ready = item(info.index.map(|i| i as usize))
                    .filter(|i| &i.song_id == song_id)
                    .map_or(0, |i| self.item_start(i));
                let start = match &self.cue_start {
                    Some((id, at)) if id == song_id => *at,
                    _ => ready,
                };
                add_next(&mut next, song_id, start);
            }
        }
        // The next items the transport queued, named by id (and by index): the whole queue, because `pending` shows one
        // entry and a jump, a stop or a repeat hides them.
        for entry in &info.queue {
            let (song_id, item_id, index) = match entry {
                QueueEntry::NextItem { song_id, item_id, index, .. } => (song_id, item_id, Some(*index as usize)),
                QueueEntry::GoNext { song_id, item_id, .. } => (song_id, item_id, None),
                _ => continue,
            };
            let at = list.as_ref().and_then(|l| l.items.iter().find(|i| &i.id == item_id).or_else(|| l.items.get(index?)));
            let start = at.map_or(0, |i| self.item_start(i));
            add_next(&mut next, song_id, start);
        }
        // The item after the playing one plays next by default.
        if let Some(i) = item(info.index.map(|i| i as usize + 1)) {
            add_next(&mut next, &i.song_id, self.item_start(i));
        }
        // The item a queued command chooses, and a song cued while this one plays: it plays next when it differs
        // from the following item, and both stay loaded.
        for p in self.pending.values() {
            match &p.cmd {
                TransportCmd::Select(s) => {
                    if let Some((l, index)) = self.selected(s) {
                        if let Some(i) = l.items.get(index) {
                            let start = self.item_start(i);
                            add_next(&mut next, &i.song_id, start);
                        }
                    }
                }
                TransportCmd::Cue(c) => {
                    add_next(&mut next, &c.song_id, self.section_start(&c.song_id, c.from_section.as_deref()));
                }
                TransportCmd::Next | TransportCmd::Prev => {
                    let to = info.index.map(|index| match &p.cmd {
                        TransportCmd::Next => index as usize + 1,
                        _ => (index as usize).saturating_sub(1),
                    });
                    if let (Some(list), Some(to)) = (list.as_ref(), to) {
                        if let Some(i) = list.items.get(to) {
                            let start = self.item_start(i);
                            add_next(&mut next, &i.song_id, start);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut predicted = self.predicted.clone();
        predicted.extend(next.iter().map(|(id, _)| id.clone()));
        predicted.extend(playing.clone());
        let uids = |ids: &BTreeSet<SongId>, songs: &HashMap<SongId, Pages>| -> Vec<u32> {
            ids.iter().filter_map(|id| songs.get(id).map(|pages| pages.uid)).collect()
        };
        let next: Vec<(u32, u64)> =
            next.iter().filter_map(|(id, at)| self.song_uids.get(id).map(|pages| (pages.uid, *at))).collect();
        let next_uids: BTreeSet<u32> = next.iter().map(|(uid, _)| *uid).collect();
        let predicted: Vec<u32> =
            uids(&predicted, &self.song_uids).into_iter().filter(|uid| !next_uids.contains(uid)).collect();
        let songs = RelevantSongs { next, predicted };
        if self.relevant_sent.as_ref() != Some(&songs) {
            let _ = self.reader.send(ReaderMsg::Relevant(songs.clone()));
            self.relevant_sent = Some(songs);
        }
    }

    /// The item a `setlist.select` names: by index or by id (CORE-API 11, 2026-11-30).
    fn selected(&self, s: &SetlistSelect) -> Option<(Arc<Setlist>, usize)> {
        let list = self.catalog.setlist(&s.setlist_id)?.clone();
        let index = match (s.index, s.item_id.as_deref()) {
            (Some(index), _) => index as usize,
            (None, Some(id)) => list.items.iter().position(|item| item.id == id)?,
            _ => return None,
        };
        (index < list.items.len()).then_some((list, index))
    }

    /// The sample a song section starts at: 0 for no section, or one the song does not have.
    fn section_start(&self, song_id: &str, section: Option<&str>) -> u64 {
        let Some(section) = section else { return 0 };
        self.catalog
            .song_by_id(song_id)
            .and_then(|s| s.song.sections.iter().find(|s| s.id == section).map(|s| s.start_sample))
            .unwrap_or(0)
    }

    /// The sample an item starts at: with an arrangement, its first block of `start_section` (early offset included),
    /// else that section's start, else 0 (CORE-API 11, 2026-11-30 player phase 5). It is the sample the audio thread
    /// checks in the page pool before the transition starts, so the reader loads its first second from there.
    fn item_start(&self, item: &SetlistItem) -> u64 {
        self.catalog.song_by_id(&item.song_id).map_or(0, |song| song.item_start(item))
    }

    // ---- transport and its mirror ----

    fn predict(&mut self, cmd: &TransportCmd) {
        let add = |list: &Setlist, from: usize, to: usize, set: &mut BTreeSet<SongId>| {
            for i in from..=to {
                if let Some(item) = list.items.get(i) {
                    set.insert(item.song_id.clone());
                }
            }
        };
        match cmd {
            TransportCmd::Cue(c) => {
                self.predicted.insert(c.song_id.clone());
            }
            TransportCmd::Select(s) => {
                // The item is named by index or by id (CORE-API 11, 2026-11-30).
                if let Some((list, index)) = self.selected(s) {
                    add(&list, index, index + 1, &mut self.predicted);
                }
            }
            TransportCmd::Next | TransportCmd::Prev => {
                let info = self.mirror.info();
                if let (Some(list), Some(index)) = (info.setlist_id.as_ref().and_then(|id| self.catalog.setlist(id)).cloned(), info.index) {
                    add(&list, (index as usize).saturating_sub(1), index as usize + 2, &mut self.predicted);
                }
            }
            _ => {}
        }
    }

    /// The item whose arrangement its song does not have (a hand-edited or older setlist file), when a
    /// `setlist.select` or a `play` names it: the item cannot play its cut, so it is refused here instead of playing
    /// the whole recording, and the desk hears once which item to fix (CORE-API 11, 2026-11-30 player phase 5).
    fn missing_arrangement(&mut self, cmd: &TransportCmd) -> Option<Rejection> {
        let (list, item) = match cmd {
            TransportCmd::Select(s) => {
                let (list, index) = self.selected(s)?;
                let item = list.items.get(index)?.clone();
                (list, item)
            }
            TransportCmd::Play(_) => {
                let info = self.mirror.info();
                let list = self.catalog.setlist(info.setlist_id.as_deref()?)?.clone();
                let item = list.items.get(info.index? as usize)?.clone();
                (list, item)
            }
            _ => return None,
        };
        let arrangement = item.arrangement_id.as_deref()?;
        let song = self.catalog.song_by_id(&item.song_id);
        if song.is_some_and(|song| song.arrangements.iter().any(|a| a.id() == arrangement)) {
            return None;
        }
        let text = format!(
            "setlist {:?} item {:?}: arrangement {arrangement:?} is not in song {:?}: it cannot play",
            list.name, item.id, item.song_id
        );
        if self.alerted_items.insert((list.id.clone(), item.id.clone())) {
            self.alert(AlertLevel::Warn, text.clone());
        }
        Some(not_found(text))
    }

    fn transport_cmd(&mut self, cmd: TransportCmd, by: String, reply: Option<oneshot::Sender<Reply>>) {
        // Nothing would play: no device runs (none chosen yet, or it failed and the engine retries).
        if matches!(cmd, TransportCmd::Play(_)) && !self.running {
            let reason = lock(&self.status.device).reason.unwrap_or(DeviceErrorReason::OpenFailed);
            if let Some(tx) = reply {
                let _ = tx.send(Err(Rejection::device(reason, "no audio device is running: choose one on the desk")));
            }
            return;
        }
        // An item the catalog has no arrangement for cannot play its cut: it is refused here, before the audio thread
        // ever sees it (CORE-API 11, 2026-11-30 player phase 5).
        if let Some(refusal) = self.missing_arrangement(&cmd) {
            if let Some(tx) = reply {
                let _ = tx.send(Err(refusal));
            }
            return;
        }
        if let TransportCmd::Cue(c) = &cmd {
            self.cue_start = Some((c.song_id.clone(), self.section_start(&c.song_id, c.from_section.as_deref())));
        }
        self.predict(&cmd);
        self.update_relevant();
        let seq = self.next_seq;
        self.next_seq += 1;
        self.pending.insert(seq, PendingCmd { cmd: cmd.clone(), by, reply });
        self.push(ToAudio::Transport { seq, cmd: Box::new(cmd) });
        self.sync_mirror();
    }

    fn sync_mirror(&mut self) {
        let end = self.shared.rendered_end();
        let mut changed = false;
        // A report the ring could not take: the audio thread sent the machine's whole state for that block, and the
        // mirror is rebuilt from it (CORE-API 11, 2026-11-30).
        let mut rebuilt: Option<(u64, u64)> = None;
        let mut kept = Kept::new();
        while let Ok(snap) = self.snapshot.pop() {
            kept = snap.kept.clone();
            rebuilt = Some(self.rebuild(snap));
            changed = true;
        }
        while let Ok(rep) = self.reports.pop() {
            // The snapshot holds every report of its block already: its command's answer still goes out, and nothing
            // is applied twice (CORE-API 11, 2026-11-30).
            if rebuilt.is_some_and(|(at, _)| rep.at() < at) {
                if let Report::Applied { seq, result, .. } = rep {
                    if let Some(p) = self.pending.remove(&seq) {
                        p.answer(result.map_err(Rejection::from));
                    }
                }
                continue;
            }
            match rep {
                Report::Applied { seq, at, result } => {
                    changed |= self.mirror_to(at);
                    if let Some(p) = self.pending.remove(&seq) {
                        let _ = self.mirror.apply(&p.cmd, &p.by, at);
                        drop(self.mirror.take_released());
                        changed = true;
                        p.answer(result.map_err(Rejection::from));
                    }
                    if self.pending.is_empty() {
                        self.predicted.clear();
                    }
                }
                Report::Catalog { at, applied, kept: now } => {
                    kept = now;
                    changed |= self.mirror_to(at);
                    // Every catalog the audio thread applied takes one off the queue, the lost reports included.
                    while self.catalogs_applied < applied {
                        self.catalogs_applied += 1;
                        if let Some((c, own)) = self.catalog_queue.pop_front() {
                            let waited = self.mirror.waiting().is_some().then(|| self.mirror.info());
                            self.mirror.set_catalog(c.clone());
                            self.mirror.drop_start_from(own);
                            drop(self.mirror.take_released());
                            if let Some(was) = waited.filter(|_| self.mirror.waiting().is_none()) {
                                self.start_dropped(&was, &c, own);
                            }
                            self.mirror_catalog = c;
                            changed = true;
                        }
                    }
                }
                Report::Transition { at, go } => {
                    // The audio thread decided from its page pool; the mirror takes the same answer at the same
                    // sample, so both machines stay equal (CORE-API 11, 2026-11-30).
                    self.mirror_to(at);
                    self.mirror.decide_transition(go, at);
                    drop(self.mirror.take_released());
                    changed = true;
                    if !go {
                        self.not_loaded();
                    }
                }
                Report::Start { at } => {
                    // The same start begins at the same sample in the mirror (CORE-API 11, 2026-11-30).
                    changed |= self.mirror_to(at);
                    self.mirror.decide_start(at);
                }
            }
        }
        if let Some((_, applied)) = rebuilt {
            // A command whose answer was lost: it may or may not have run, so it is answered with an error and the
            // desk re-reads the transport the rebuild pushes (CORE-API 11, 2026-11-30).
            let lost: Vec<u64> = self.pending.range(..=applied).map(|(seq, _)| *seq).collect();
            for seq in lost {
                if let Some(p) = self.pending.remove(&seq) {
                    p.answer(Err(Rejection::device(DeviceErrorReason::Lost, LOST_REPORT)));
                }
            }
            if self.pending.is_empty() {
                self.predicted.clear();
            }
        }
        changed |= self.mirror_to(end);
        if changed {
            self.push_transport();
            self.update_relevant();
        }
        let song_id = self.mirror.info().song_id;
        if song_id != self.solo_song {
            self.solo_song = song_id;
            if self.solos.iter().any(|(src, _)| matches!(src, Source::Stem(_))) {
                self.push_solos();
            }
        }
        if self.catalog_queue.is_empty() && !self.replaced.is_empty() {
            self.catalogs_arrived(&kept);
        }
        self.release_held();
        self.pad_follow();
    }

    /// The audio thread could not record some of its reports: the mirror becomes its machine, as the snapshot has it,
    /// and the catalogs it has applied are caught up (CORE-API 11, 2026-11-30). Returns the snapshot's sample and the
    /// last command it applied.
    fn rebuild(&mut self, snap: Snapshot) -> (u64, u64) {
        let at = snap.machine.at();
        while self.catalogs_applied < snap.catalogs {
            self.catalogs_applied += 1;
            self.catalog_queue.pop_front();
        }
        self.mirror = snap.machine;
        self.mirror_catalog = self.mirror.catalog().clone();
        self.mirror_t = at;
        self.alert(
            AlertLevel::Warn,
            format!("the engine's transport reports fell behind ({} lost): the desk re-read the transport", snap.drops),
        );
        (at, snap.applied_seq)
    }

    /// The transition due could not start (the next item's first second is not in the page pool). An auto transition is
    /// held and the item plays to its end; a `go_next` press stays queued and is tried again at the next bar. One alert
    /// per press, not one per try (CORE-API 11, 2026-11-30).
    fn not_loaded(&mut self) {
        let info = self.mirror.info();
        let press = info.queue.iter().find_map(|e| match e {
            QueueEntry::GoNext { id, .. } => Some(*id),
            _ => None,
        });
        if press.is_some() && press == self.alerted_press {
            return;
        }
        self.alerted_press = press;
        let text = match press {
            Some(_) => "the next song is not loaded: the go now waits and is tried again at the next bar".to_string(),
            None => {
                let song = info.song_id.unwrap_or_default();
                format!("the next song is not loaded: {song} plays to its end, then the next item starts")
            }
        };
        self.alert(AlertLevel::Warn, text);
    }

    /// The save that made catalog `new`, whose first `own` songs are its own, dropped the start that waited (`was`): the
    /// desk hears which song and why (CORE-API 11, 2026-11-30).
    fn start_dropped(&self, was: &TransportInfo, new: &Catalog, own: usize) {
        let Some(id) = &was.song_id else { return };
        let title = self.mirror_catalog.song_by_id(id).map_or(id, |s| &s.song.title);
        let list = was.setlist_id.as_ref().and_then(|list| new.setlist(list));
        let same_row = |row: &SetlistItem| was.item_id.as_ref() == Some(&row.id) && row.song_id == *id;
        let why = if !new.songs.iter().take(own).any(|s| s.song.id == *id) {
            "the song was deleted"
        } else if was.item_id.is_some() && !list.is_some_and(|list| list.items.iter().any(same_row)) {
            "its setlist row is gone or has another song"
        } else {
            "the section or the arrangement it starts with is gone"
        };
        self.alert(AlertLevel::Warn, format!("{title:?} does not start: {why}"));
    }

    /// Renders the mirror up to engine sample `t` in the audio thread's blocks; emits its MIDI cues.
    fn mirror_to(&mut self, t: u64) -> bool {
        let mut changed = false;
        while self.mirror_t + BLOCK as u64 <= t {
            let block_start = self.mirror_t;
            let plan = self.mirror.render(block_start, BLOCK as u32);
            for m in plan.markers.iter() {
                let sample = block_start + m.frame as u64;
                let cue = match m.event {
                    TransportEvent::Changed => {
                        changed = true;
                        None
                    }
                    TransportEvent::SongStart { song, setlist_index } => {
                        let program = self.mirror_catalog.song(song).and_then(|s| s.song.midi.program);
                        Some(Cue::SongStart { program, setlist_index })
                    }
                    TransportEvent::SectionStart { song, index } => self
                        .mirror_catalog
                        .song(song)
                        .and_then(|s| s.song.sections.get(index as usize))
                        .map(|s| Cue::SectionStart { index, kind: s.kind }),
                    TransportEvent::Stopped => Some(Cue::Stop),
                    TransportEvent::StartLate { song } => {
                        let title = self.mirror_catalog.song(song).map_or("", |s| &s.song.title);
                        self.alert(
                            AlertLevel::Warn,
                            format!("the audio of {title:?} came late: it started after 3 s with what was loaded"),
                        );
                        None
                    }
                };
                if let Some(cue) = cue {
                    self.emit(EngineEvent::Cue { sample, cue });
                }
            }
            self.mirror_t += BLOCK as u64;
        }
        changed
    }

    fn push_transport(&mut self) {
        let info = self.mirror.info();
        *lock(&self.status.transport) = info.clone();
        self.emit(EngineEvent::Transport(info));
        self.last_push = Instant::now();
    }

    fn internal_stop(&mut self, by: &str) {
        let cmd = TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None });
        self.transport_cmd(cmd, by.to_string(), None);
    }

    // ---- device ----

    fn set_status(&mut self, status: DeviceStatus) -> DeviceStatus {
        *lock(&self.status.device) = status.clone();
        status
    }

    /// A device that does not run: its reason, and why in plain words (CORE-API 11, 2026-11-30).
    fn failed(&mut self, f: &DeviceFault) -> DeviceStatus {
        self.set_status(DeviceStatus {
            ok: false,
            reason: Some(f.reason),
            message: Some(f.message.clone()),
            opened: None,
        })
    }

    fn emit_failed(&mut self, f: &DeviceFault) {
        let status = self.failed(f);
        self.emit(EngineEvent::Device { status, info: None });
    }

    /// Lists the devices for the desk, while nothing runs. A listing that fails keeps the last good list the desk saw:
    /// a driver that stops answering must not look like a PC with no audio devices, and the alert says why.
    fn refresh_devices(&mut self) {
        if self.running {
            return;
        }
        match self.backend.devices() {
            Ok(list) => *lock(&self.status.devices) = Ok(list),
            Err(fault) => {
                self.alert(AlertLevel::Warn, format!("the audio devices could not be listed: {}", fault.message));
                let mut devices = lock(&self.status.devices);
                if devices.is_err() {
                    *devices = Err(fault);
                }
            }
        }
    }

    /// Opens `device` and resolves it anew: a Windows default device is the endpoint that is the default now.
    fn open(&mut self, device: &Device, restart: bool) -> Result<DeviceInfo, DeviceFault> {
        self.open_target(device, &OpenTarget::of(device), restart)
    }

    /// Opens the target the engine resolved for `device` when it last opened, if it did: the retry after a loss opens
    /// that same endpoint, never the Windows default of this moment. Until something has opened once, each retry
    /// resolves anew (CORE-API 11, 2026-11-30).
    fn reopen(&mut self, device: &Device, restart: bool) -> Result<DeviceInfo, DeviceFault> {
        match self.resolved.clone().filter(|(d, _)| d == device) {
            Some((_, target)) => self.open_target(device, &target, restart),
            None => self.open(device, restart),
        }
    }

    /// Checks `target` in the child and starts it. What opened is kept, so the retry after a loss opens the same
    /// endpoint.
    fn open_target(&mut self, device: &Device, target: &OpenTarget, restart: bool) -> Result<DeviceInfo, DeviceFault> {
        self.close();
        self.collect_core();
        // A driver that crashes or hangs while it is only being checked must not stop the engine (CORE-API 11,
        // 2026-11-30 device check): the check runs in a child process, and a failed one never starts the device.
        let target = self.backend.probe(target)?;
        let Some(mut core) = self.core.take() else {
            return Err(DeviceFault {
                reason: DeviceErrorReason::Lost,
                message: "the last audio device has not let go of the audio engine yet".into(),
            });
        };
        core.prepare_start(restart, self.ears_faded);
        let mut cell = CoreCell::new(core, self.core_home_tx.clone());
        let callback: AudioCallback = Box::new(move |io: AudioIo<'_>| cell.process(io));
        let tx = self.ctl_tx.clone();
        let shared = self.shared.clone();
        let on_fault: FaultCallback = Box::new(move |f| {
            let _ = tx.send(Ctl::Fault(f));
            shared.wake_control();
        });
        self.shared.device_up.store(true, std::sync::atomic::Ordering::Release);
        match self.backend.start(&target, callback, on_fault) {
            Ok(info) if info.sample_rate == RATE => {
                self.running = true;
                self.resolved = Some((device.clone(), target));
                Ok(info)
            }
            Ok(info) => {
                self.backend.stop();
                self.core_home();
                Err(rate_fault(&info.name, info.sample_rate, &target.device))
            }
            Err(f) => {
                self.core_home();
                Err(f)
            }
        }
    }

    fn close(&mut self) {
        if self.running {
            self.backend.stop();
            self.running = false;
            self.core_home();
        }
    }

    /// The device callback has stopped: the core comes back, and the phones hear that no device runs.
    fn core_home(&mut self) {
        self.wait_core();
        self.shared.device_up.store(false, std::sync::atomic::Ordering::Release);
    }

    fn device_opened(&mut self, info: DeviceInfo) {
        self.opened_once = true;
        self.retry_at = None;
        self.dev_info = Some(info.clone());
        // The endpoint that runs, while the patch names the Windows default device (CORE-API 11, 2026-11-30).
        let opened = self.resolved.as_ref().filter(|(_, t)| t.convert).map(|(_, t)| t.device.output_name.clone());
        let status = self.set_status(DeviceStatus { ok: true, reason: None, message: None, opened });
        self.emit(EngineEvent::Device { status, info: Some(info) });
    }

    /// The device the engine runs or retries, and the one its patch names.
    fn set_device(&mut self, device: Device) {
        if let Some(p) = self.patch.as_mut() {
            p.device = device.clone();
        }
        *lock(&self.status.selected) = Some(device.clone());
        self.device = Some(device);
    }

    /// Opens a newly chosen device (CORE-API 11). One that does not open while another device runs is dropped: the
    /// engine goes back to the device in force, through safe start. When no device ran, it is kept and retried every
    /// 2 s. Either way the device the engine runs or retries is `selected_device`.
    fn select_device(&mut self, device: Device) -> Reply {
        let restart = self.opened_once;
        let in_force = self.device.clone().filter(|d| self.running && *d != device);
        match self.open(&device, restart) {
            Ok(info) => {
                self.set_device(device);
                self.device_opened(info);
                Ok(())
            }
            Err(f) => {
                match in_force {
                    Some(previous) => {
                        self.set_device(previous.clone());
                        match self.reopen(&previous, true) {
                            Ok(info) => self.device_opened(info),
                            Err(lost) => self.lost(lost),
                        }
                    }
                    None => {
                        self.set_device(device);
                        // This device was never opened: its retries resolve anew, never to the endpoint of an
                        // earlier choice (CORE-API 11, 2026-11-30).
                        self.resolved = None;
                        self.emit_failed(&f);
                        self.retry_at = Some(Instant::now() + RETRY);
                    }
                }
                Err(Rejection::device(f.reason, f.message))
            }
        }
    }

    /// The running device failed (ROUTING 1): phones get silence packets, the transport stops with its 50 ms
    /// ramp, and the engine retries every 2 s.
    fn fault(&mut self, f: DeviceFault) {
        if !self.running {
            return;
        }
        self.close();
        self.lost(f);
    }

    fn lost(&mut self, f: DeviceFault) {
        self.internal_stop("engine (device lost)");
        if let Some(core) = self.core.as_mut() {
            core.run_offline(STOP_BLOCKS);
        }
        self.sync_mirror();
        self.emit_failed(&f);
        // A Windows default endpoint names the one it opened (never the new default) and sends the engineer to choose
        // another one; a named device comes back by itself when it is plugged in again, so the fault speaks
        // (CORE-API 11, 2026-11-30).
        let alert = match self.resolved.as_ref().filter(|(_, t)| t.convert) {
            Some((_, t)) => format!(
                "audio device lost: {} (the Windows default when it was chosen) is gone: choose a device on the Inputs page",
                t.device.output_name
            ),
            None => format!("audio device lost: {}", f.message),
        };
        self.alert(AlertLevel::Danger, alert);
        self.retry_at = Some(Instant::now() + RETRY);
        self.refresh_devices();
    }

    fn timers(&mut self) {
        let now = Instant::now();
        if self.running && self.core.is_some() {
            // The backend dropped its callback on its own.
            self.running = false;
            self.shared.device_up.store(false, std::sync::atomic::Ordering::Release);
            self.lost(DeviceFault { reason: DeviceErrorReason::Lost, message: "the audio stream ended".into() });
        }
        if !self.running {
            if let (Some(device), Some(at)) = (self.device.clone(), self.retry_at) {
                if now >= at {
                    match self.reopen(&device, self.opened_once) {
                        Ok(info) => {
                            self.device_opened(info);
                            self.alert(AlertLevel::Info, "audio device back".into());
                        }
                        Err(f) => {
                            // Every failed open says why, in plain words (CORE-API 11, 2026-11-30); a retry that
                            // changes nothing stays quiet on the wire.
                            let before = lock(&self.status.device).clone();
                            let status = self.failed(&f);
                            if status != before {
                                self.emit(EngineEvent::Device { status, info: None });
                            }
                            self.retry_at = Some(Instant::now() + RETRY);
                        }
                    }
                }
            }
        }
        if lock(&self.status.transport).state != TransportState::Stopped && now.duration_since(self.last_push) >= TRANSPORT_PUSH {
            self.push_transport();
        }
        let current = self.catalog.clone();
        self.catalogs_alive.retain(|c| Arc::strong_count(c) > 1 || Arc::ptr_eq(c, &current));
    }

    fn drain_meters(&mut self) {
        let mut last = None;
        while let Ok(f) = self.meters.pop() {
            last = Some(f);
        }
        let Some(f) = last else { return };
        let mut m = Meters::default();
        if let Some(p) = &self.patch {
            for input in &p.inputs {
                let n = input.input as usize;
                if (1..=MAX_IN).contains(&n) {
                    m.inputs.insert(input.input, peak_db(f.inputs[n - 1]));
                }
            }
        }
        let outs = self.dev_info.as_ref().map_or(0, |i| (i.outputs as usize).min(MAX_OUT));
        for ch in 0..outs {
            m.outputs.insert(ch as u32 + 1, peak_db(f.outputs[ch]));
        }
        for (g, id) in self.groups.iter().enumerate() {
            m.groups.insert(id.clone(), peak_db(f.groups[g]));
            m.group_sources.insert(id.clone(), peak_db(f.group_sources[g]));
        }
        if f.stem_song != 0 {
            // What a catalog on its way replaces may be what plays.
            let replaced = self.replaced.values().map(|(_, pages)| pages);
            if let Some(pages) = self.song_uids.values().chain(replaced).find(|pages| pages.uid == f.stem_song) {
                for (i, id) in pages.ids.iter().enumerate().take(f.stem_count as usize) {
                    if let Some(id) = id {
                        m.stems.insert(id.clone(), peak_db(f.stems[i]));
                    }
                }
            }
        }
        for (source, peak) in
            [Source::Click, Source::Guide, Source::Fx(FxKind::Reverb), Source::Fx(FxKind::Delay), Source::House].into_iter().zip(f.misc)
        {
            m.others.insert(source, peak_db(peak));
        }
        for (slot, who) in self.slot_of.iter().enumerate() {
            let Some(id) = who else { continue };
            let Some(mu) = self.musicians.get(id) else { continue };
            let mm = f.mixes[slot];
            if mm.epoch == mu.epoch {
                m.mixes.insert(id.clone(), [peak_db(mm.left), peak_db(mm.right)]);
                m.limiter_gr.insert(id.clone(), mm.gr_db.max(0.0));
            }
        }
        self.emit(EngineEvent::Meters(m));
    }

    fn flush(&mut self) {
        self.collect_core();
        self.sync_mirror();
        self.update_relevant();
        // The pad's files are decoded on a thread of their own: what it was asked for plays from the next block.
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.pad.loading() && Instant::now() < deadline {
            self.pad.wait(deadline.saturating_duration_since(Instant::now()));
            self.pad_follow();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        if self.reader.send(ReaderMsg::Sync(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }

    fn shutdown(&mut self) {
        if self.running {
            let start = self.shared.rendered_end();
            self.push(ToAudio::Shutdown);
            let deadline = Instant::now() + Duration::from_millis(250);
            while Instant::now() < deadline && self.shared.rendered_end() < start + FADE_OUT_FRAMES as u64 + 2 * BLOCK as u64 {
                std::thread::sleep(Duration::from_millis(2));
            }
            self.close();
        }
        let _ = self.reader.send(ReaderMsg::Stop);
        self.phones.stop();
        self.shared.wake_packet();
        self.drain_trash();
    }
}
