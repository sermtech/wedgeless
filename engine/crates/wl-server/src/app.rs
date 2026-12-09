//! The shared server state, the router, and serving it on two doors: HTTPS and plain HTTP (CORE-API 1, 11).

use crate::auth::{Auth, ConnId, Seats, Session};
use crate::engine::EngineControl;
use crate::error::ServerError;
use crate::library::LibraryStore;
use crate::midi_io::{self, MidiIo, MidiIoError};
use crate::roots;
use crate::supervise::{spawn_vital, vital_blocking};
use crate::{audio_ws, persist, tls, ws};
use axum::extract::{ConnectInfo, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, Notify};
use tower_http::services::ServeDir;
use wl_audio::{EngineCommand, EngineEvent, Meters};
use wl_core::midi::{map_input, MapCtx, Mapped, MidiIn};
use wl_core::types::limits::{PAD_FADE_MS, PAD_MAX_DB};
use wl_core::mixer::MixState;
use wl_core::protocol::{check_leader_ranges, encode_server};
use wl_core::routing::{self, ConfirmBook, DeviceCaps, RouteCtx, ValidPatch};
use wl_core::transport::Catalog;
use wl_core::types::*;

/// Frames queued for one socket before pushes to it are dropped (a dropped `delta` shows as a `seq` gap, and the
/// client asks for a fresh `state`).
const CONN_QUEUE: usize = 512;
/// How long the server waits for the engine's answer to a command.
const ENGINE_TIMEOUT: Duration = Duration::from_secs(5);
/// Debounce of state.json writes.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(200);
/// How long MIDI learn runs before it ends by itself (CORE-API 11, 2026-11-30).
const MIDI_LEARN_MS: u64 = 30_000;

/// One frame for a socket; `seq` is set for a `delta`.
pub(crate) struct Out {
    pub text: String,
    pub seq: Option<u64>,
}

/// The one library job (see `Inner::job`).
pub(crate) enum Job {
    Import,
    /// `song.render_cancel` sets the flag: the render stops between stems.
    Render(Arc<AtomicBool>),
}

/// A `/ws` socket as the fan-out sees it. The registry's `session` is the one that counts: the socket task reads it
/// before every message, and admin actions (role change, PIN change, takeover) change it here.
pub(crate) struct ConnEntry {
    tx: mpsc::Sender<Out>,
    kill: Arc<Notify>,
    pub session: Session,
    /// `/desk` from this PC (peer localhost and our own Origin): the engineer without a PIN.
    pub local: bool,
    /// It has had a `state`, so it gets `delta`, `transport` and the other pushes.
    pub has_state: bool,
    /// The last `rtc.offer` times, for the 3 in 10 s limit (CORE-API 11, 2026-11-30).
    pub offers: Vec<Instant>,
    /// The waveforms it waits for now (`ws::AskedWaveform`).
    pub waveforms: usize,
    alerted: bool,
    seq: u64,
}

/// The last waveform that could not be worked out (`AppState::waveform_lock`).
pub(crate) struct FailedWaveform {
    pub song_id: SongId,
    pub at: Instant,
    pub rejection: Rejection,
}

/// What a change touches, for `delta` pushes (CORE-API 5.4: paths into each client's own `state`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Topic {
    Mix(MusicianId),
    Musicians,
    EarsFaded,
    StageLocked,
    Device,
    Setlist,
    Sources,
    Strips(u32),
    Fx,
    /// `fx_sends` (`strip.set_fx_send`).
    FxSends,
    GroupLevels,
    /// `group_mutes` (`tracks.set_group_mute`).
    GroupMutes,
    /// `stem_levels` (`tracks.set_stem`, CORE-API 11, 2026-11-30).
    StemLevels,
    Patch,
    Safety,
    Midi,
    LibraryPath,
    Catalog,
    LibraryGroups,
    Devices,
    MidiPorts,
    /// `join` (the WiFi name and the band password, `settings.set`).
    Join,
    /// `import_roots` (`settings.set`, `library.set_path`).
    ImportRoots,
    /// `midi.learning` (CORE-API 11, 2026-11-30).
    MidiLearning,
    /// `player` (`settings.set {player}`; CORE-API 11, 2026-11-30).
    Player,
    /// The pad: `pad.set` and the engine's `Pad` events (CORE-API 11, 2026-11-30).
    Pad,
}

/// Everything behind the one lock.
pub(crate) struct Inner {
    /// Musicians, safety, ears_faded, stage lock, strips, fx, group levels, MIDI, library path. Mixes, PINs, tokens
    /// and the patch live in their owners below and are put back by `snapshot`.
    pub saved: SavedState,
    pub mixes: MixState,
    pub auth: Auth,
    pub seats: Seats,
    pub confirms: ConfirmBook,
    pub patch: Option<ValidPatch>,
    pub library: Arc<LibraryStore>,
    pub groups: Vec<StemGroup>,
    pub catalog: Arc<Catalog>,
    /// `song.import` staging folders by draft song id, for `song.save`.
    pub drafts: BTreeMap<SongId, PathBuf>,
    /// The one library job running (`song.import` or `song.render_copy`; CORE-API 11, 2026-11-30 phase 6): one at
    /// a time, `busy` for the next.
    pub job: Option<Job>,
    pub caps: Option<DeviceCaps>,
    pub devices: Vec<DeviceListing>,
    pub midi_ports: MidiPorts,
    pub stats: BTreeMap<MusicianId, PhoneStats>,
    pub conns: BTreeMap<ConnId, ConnEntry>,
    /// The last messages to phones, oldest first: the message id, the socket that sent it and the musicians it went
    /// to, for `message.seen` (CORE-API 11, 2026-11-27 wave 3). Messages are not saved.
    pub messages: VecDeque<(String, ConnId, Vec<MusicianId>)>,
    /// Live `/audio` sockets: a generation per musician and the way to close it.
    pub audio: BTreeMap<MusicianId, (u64, Arc<Notify>)>,
    pub audio_gen: u64,
    /// The WebRTC audio path, once its UDP socket is bound (`start_rtc`).
    pub rtc: Option<Arc<crate::rtc::RtcService>>,
    /// Alerts from loading the saved state (a patch with confirms), for each engineer's first `state`.
    pub load_alerts: Vec<Alert>,
    /// The library files skipped right now (path -> reason), so a refresh warns again only when the reason
    /// changes or the file was fixed and broke again (CORE-API 11, 2026-11-30).
    pub catalog_problems: BTreeMap<String, String>,
    /// The last transport the engine reported.
    pub transport: TransportInfo,
    /// Each song's live stem levels and mutes (`tracks.set_stem`, CORE-API 11, 2026-11-30): show state, never saved.
    /// A song's entry is dropped when it stops being the playing, ready or next one.
    pub stem_levels: BTreeMap<SongId, BTreeMap<StemId, StemLevel>>,
    /// Whether the pad plays (`pad.set {on}`, CORE-API 11, 2026-11-30): show state, never saved.
    pub pad_on: bool,
    /// The pad's key and problem as the engine last reported them (`EngineEvent::Pad`), None until it did.
    pub pad_live: Option<(Option<String>, Option<String>)>,
    last_transport_push: Instant,
    meters_engineer: Option<Meters>,
    meters_phones: Option<Meters>,
    last_hw_refresh: Option<Instant>,
    /// MIDI learn (CORE-API 11, 2026-11-30): while it is on, the socket that switched it on and when it ends.
    pub midi_learning: Option<(ConnId, Instant)>,
}

/// Which door a request came in on (CORE-API 1, 11): HTTPS (8843) or plain HTTP (8842). Both serve the same router;
/// every request carries its door, so the local-engineer rule takes only that door's own origins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Door {
    Https,
    Plain,
}

impl Door {
    /// How this door's origins start.
    fn scheme(self) -> &'static str {
        match self {
            Door::Https => "https://",
            Door::Plain => "http://",
        }
    }
}

/// Everything the sockets share: the saved state (persisted on every change), the `MixState`, `Auth`, `Seats`, the
/// `ConfirmBook`, the library, the engine, and the push fan-out to every socket. Locks are held briefly and never
/// across an `.await`.
pub struct AppState {
    pub(crate) data_dir: PathBuf,
    pub(crate) own_origins: Vec<String>,
    pub(crate) engine: Arc<dyn EngineControl>,
    inner: Mutex<Inner>,
    next_conn: AtomicU64,
    dirty: Notify,
    save_lock: Mutex<()>,
    /// One catalog refresh at a time (saves and deletes run beside their sockets, CORE-API 11): a refresh that read the
    /// library earlier can never install its older catalog after a newer one.
    pub(crate) catalog_lock: tokio::sync::Mutex<()>,
    /// One live stem change at a time (`tracks.set_stem`, `keep_stems`, `reset_stems`): its show state moves only after
    /// the engine accepted it, so two quick changes to the same stem end with the state the engine plays (review wave 1,
    /// finding 3).
    pub(crate) stem_lock: tokio::sync::Mutex<()>,
    /// One waveform is worked out at a time (`ws::waveform_of`): the stem reader reads from the same disk. Holds the
    /// last one that failed, for those who asked while it ran.
    pub(crate) waveform_lock: tokio::sync::Mutex<Option<FailedWaveform>>,
    started: Instant,
    pub(crate) background: OnceLock<Weak<AppState>>,
    hw_refreshing: AtomicBool,
    midi_tx: mpsc::UnboundedSender<MidiIn>,
    midi_rx: Mutex<Option<mpsc::UnboundedReceiver<MidiIn>>>,
    midi: Mutex<Option<MidiIo>>,
    /// FlexASIO's settings file, which `device.select` writes when the exclusive mode changes (`None`: no
    /// `USERPROFILE`; a test points it at a temp folder so the real file is never touched).
    pub(crate) flexasio_path: Option<PathBuf>,
    /// MIDI learn's duration in milliseconds, `MIDI_LEARN_MS` in production (tests inject a short one).
    midi_learn_ms: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn rej(code: ErrorCode, message: impl Into<String>) -> Rejection {
    Rejection::new(code, message)
}

/// The sources a mix may use (`MixState::set_known_sources`): every patch input (a stereo pair by its first channel),
/// every library group, click, guide, the two effect returns and `house`.
pub(crate) fn known_sources(patch: Option<&ValidPatch>, groups: &[StemGroup]) -> BTreeSet<Source> {
    let mut set: BTreeSet<Source> =
        [Source::Click, Source::Guide, Source::Fx(FxKind::Reverb), Source::Fx(FxKind::Delay), Source::House]
            .into_iter()
            .collect();
    set.extend(groups.iter().map(|g| Source::Group(g.id.clone())));
    if let Some(p) = patch {
        set.extend(p.patch().inputs.iter().map(|i| Source::Input(i.input)));
    }
    set
}

fn to_value<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).expect("contract types serialize to JSON")
}

fn key(s: &str) -> PathKey {
    PathKey::Key(s.to_string())
}

fn change(path: Vec<PathKey>, value: Value) -> Change {
    Change { path, value }
}

/// Peak of two readings: silence (null) is below every level.
fn max_db(a: Db, b: Db) -> Db {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

/// Folds a reading into the peaks since the last push: the louder level, the most gain reduction.
fn merge_meters(acc: &mut Option<Meters>, m: &Meters) {
    let Some(acc) = acc else {
        *acc = Some(m.clone());
        return;
    };
    for (k, v) in &m.inputs {
        let e = acc.inputs.entry(*k).or_insert(None);
        *e = max_db(*e, *v);
    }
    for (k, v) in &m.groups {
        let e = acc.groups.entry(k.clone()).or_insert(None);
        *e = max_db(*e, *v);
    }
    for (k, v) in &m.group_sources {
        let e = acc.group_sources.entry(k.clone()).or_insert(None);
        *e = max_db(*e, *v);
    }
    for (k, v) in &m.others {
        let e = acc.others.entry(k.clone()).or_insert(None);
        *e = max_db(*e, *v);
    }
    for (k, v) in &m.stems {
        let e = acc.stems.entry(k.clone()).or_insert(None);
        *e = max_db(*e, *v);
    }
    for (k, v) in &m.outputs {
        let e = acc.outputs.entry(*k).or_insert(None);
        *e = max_db(*e, *v);
    }
    for (k, [l, r]) in &m.mixes {
        let e = acc.mixes.entry(k.clone()).or_insert([None, None]);
        *e = [max_db(e[0], *l), max_db(e[1], *r)];
    }
    for (k, v) in &m.limiter_gr {
        let e = acc.limiter_gr.entry(k.clone()).or_insert(0.0);
        *e = e.max(*v);
    }
}

pub(crate) fn setlist_view(catalog: &Catalog, t: &TransportInfo) -> SetlistView {
    match t.setlist_id.as_deref().and_then(|id| catalog.setlist(id)) {
        Some(s) => SetlistView { id: Some(s.id.clone()), index: t.index, items: s.items.clone() },
        None => SetlistView { id: None, index: None, items: Vec::new() },
    }
}

fn host_of(origin: &str) -> String {
    let rest = origin.split("://").nth(1).unwrap_or(origin);
    rest.rsplit_once(':').map(|(h, _)| h).unwrap_or(rest).to_string()
}

/// This server's origin on one door with `host`: the scheme and port of that door's first origin.
fn origin_with_host(own_origins: &[String], host: &str) -> Option<String> {
    let first = own_origins.first()?;
    let (scheme, rest) = first.split_once("://")?;
    let port = rest.rsplit_once(':').map(|(_, p)| p.trim_end_matches('/'))?;
    Some(format!("{scheme}://{host}:{port}/"))
}

/// The LAN addresses this server has an origin for, best first (`join.candidates`).
fn join_candidates(own_origins: &[String]) -> Vec<String> {
    let hosts: BTreeSet<String> = own_origins.iter().map(|o| host_of(o)).collect();
    crate::network::candidates().into_iter().filter(|h| hosts.contains(h)).collect()
}

/// The phone join address for the desk's QR code on one door: the engineer's pick (`settings.set {join_host}`), else
/// the best LAN address (`candidates`), else the first LAN IPv4 origin, else the first that is not this PC.
fn join_url(own_origins: &[String], picked: Option<&str>, candidates: &[String]) -> String {
    let best = picked.or_else(|| candidates.first().map(String::as_str));
    if let Some(url) = best.and_then(|h| origin_with_host(own_origins, h)) {
        return url;
    }
    let lan = own_origins.iter().find(|o| host_of(o).parse::<Ipv4Addr>().is_ok_and(|ip| !ip.is_loopback()));
    let other = own_origins.iter().find(|o| {
        let h = host_of(o);
        h != "localhost" && h != "127.0.0.1" && !h.starts_with('[')
    });
    let url = lan.or(other).or(own_origins.first()).cloned().unwrap_or_default();
    format!("{}/", url.trim_end_matches('/'))
}

/// A musician id from a name: lowercase kebab ASCII, unique, never `default` (the safety book's key).
pub(crate) fn new_musician_id(name: &str, taken: &[Musician]) -> String {
    let mut base = String::new();
    let mut gap = false;
    for ch in name.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            if gap && !base.is_empty() {
                base.push('-');
            }
            gap = false;
            base.push(c);
        } else {
            gap = true;
        }
    }
    if base.is_empty() {
        base = "musician".into();
    }
    let used = |id: &str| id == "default" || taken.iter().any(|m| m.id == id);
    let mut id = base.clone();
    let mut n = 2;
    while used(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// Every library group has a house level in the saved state: 0 dB until the leader or the desk sets one.
fn fill_group_levels(saved: &mut SavedState, groups: &[StemGroup]) {
    for g in groups {
        saved.group_levels.entry(g.id.clone()).or_insert(Some(0.0));
    }
}

/// Every library group has a house mute in the saved state: off until the leader or the desk sets one.
fn fill_group_mutes(saved: &mut SavedState, groups: &[StemGroup]) {
    for g in groups {
        saved.group_mutes.entry(g.id.clone()).or_insert(false);
    }
}

/// The engineer state's `devices`: the listings with how each one's exclusive mode is chosen (CORE-API 11).
pub(crate) fn device_choices(listed: &[DeviceListing]) -> Vec<DeviceChoice> {
    listed.iter().map(DeviceChoice::from).collect()
}

/// The channels of the listed device a patch's device names (input and output may be listed apart).
pub(crate) fn caps_of(listed: &[DeviceListing], device: &Device) -> Option<DeviceCaps> {
    let find = |name: &str| listed.iter().find(|d| d.driver == device.driver && d.name == name);
    match (find(&device.input_name), find(&device.output_name)) {
        (Some(i), Some(o)) => Some(DeviceCaps { inputs: i.inputs, outputs: o.outputs }),
        _ => None,
    }
}

impl Inner {
    pub fn musician(&self, id: &str) -> Option<&Musician> {
        self.saved.musicians.iter().find(|m| m.id == id)
    }

    pub fn musician_ids(&self) -> Vec<MusicianId> {
        self.saved.musicians.iter().map(|m| m.id.clone()).collect()
    }

    pub fn musician_infos(&self) -> Vec<MusicianInfo> {
        self.saved
            .musicians
            .iter()
            .map(|m| MusicianInfo { id: m.id.clone(), name: m.name.clone(), role: m.role, joined: self.seats.is_joined(&m.id) })
            .collect()
    }

    /// Validates a patch against the current device, groups and musicians (`routing::load_saved`: its own confirms
    /// are trusted).
    pub fn reload_patch(&self, patch: Patch) -> Result<(ValidPatch, Option<Alert>), ErrorCode> {
        let ids = self.musician_ids();
        let ctx = RouteCtx { caps: self.caps, groups: &self.groups, musicians: &ids };
        routing::load_saved(patch, &ctx)
    }

    /// After the patch or the groups changed: the new known sources, and every mix gets a silent send for a source
    /// it did not have yet (so phones see the new channel, at silence). Returns the mixes that changed.
    /// Sends of sources that are no longer known (an input the patch dropped) are removed. `house` is never added by
    /// itself. Every library group also has a house level (0 dB until set), so the leader's and the desk's lists show
    /// them all.
    pub fn sync_sources(&mut self) -> Vec<(MusicianId, Mix)> {
        let known = known_sources(self.patch.as_ref(), &self.groups);
        let before = self.mixes.all().clone();
        self.mixes.set_known_sources(known.clone());
        self.mixes.prune_unknown();
        for id in self.musician_ids() {
            let Some(mix) = self.mixes.get(&id) else { continue };
            let missing: Vec<Source> =
                known.iter().filter(|s| **s != Source::House && !mix.sends.contains_key(*s)).cloned().collect();
            for source in missing {
                let _ = self.mixes.apply(&id, &MixCmd::SetSend(SetSend { source, db: None }));
            }
        }
        fill_group_levels(&mut self.saved, &self.groups);
        fill_group_mutes(&mut self.saved, &self.groups);
        self.musician_ids()
            .into_iter()
            .filter_map(|id| {
                let mix = self.mixes.get(&id)?;
                (before.get(&id) != Some(mix)).then(|| (id, mix.clone()))
            })
            .collect()
    }

    /// `strips` of the engineer's state: the strip of every patch input, each module at its defaults until the desk
    /// changes it, and any other saved strip.
    pub fn strips(&self) -> BTreeMap<u32, ChainSpec> {
        let mut strips = self.saved.strips.clone();
        if let Some(p) = &self.patch {
            for input in &p.patch().inputs {
                strips.entry(input.input).or_insert_with(|| crate::ws::default_strip(input.input));
            }
        }
        strips
    }

    /// `sources` of a phone's state (CORE-API 11): every source in its mix, with the engineer's names.
    pub fn sources(&self, mix: &Mix) -> Vec<SourceInfo> {
        let inputs = self.patch.as_ref().map(|p| p.patch().inputs.as_slice()).unwrap_or(&[]);
        mix.sends
            .keys()
            .map(|source| {
                let (name, role, color) = match source {
                    Source::Input(n) => match inputs.iter().find(|i| i.input == *n) {
                        Some(i) => (i.name.clone(), i.role.clone(), i.color.clone()),
                        None => (format!("In {n}"), "other".to_string(), None),
                    },
                    Source::Group(g) => {
                        let name = self.groups.iter().find(|x| &x.id == g).map(|x| x.name.clone()).unwrap_or(g.clone());
                        (name, "group".to_string(), None)
                    }
                    Source::House => ("House".to_string(), "group".to_string(), None),
                    Source::Click => ("Click".to_string(), "click".to_string(), None),
                    Source::Guide => ("Guide".to_string(), "guide".to_string(), None),
                    Source::Fx(FxKind::Reverb) => ("Reverb".to_string(), "fx".to_string(), None),
                    Source::Fx(FxKind::Delay) => ("Delay".to_string(), "fx".to_string(), None),
                    other => (other.to_string(), "other".to_string(), None),
                };
                SourceInfo { source: source.clone(), name, role, color }
            })
            .collect()
    }
}

impl AppState {
    /// FlexASIO's settings file somewhere else: a test points it at a temp folder, so the real file is never touched.
    pub fn with_flexasio_path(mut self, path: PathBuf) -> Self {
        self.flexasio_path = Some(path);
        self
    }

    /// `own_origins`: this server's origins on both doors (`https://<host>:8843` and `http://<host>:8842` for each
    /// local name), for the local-engineer rule and the join card. A state with no band password (a first run, or a
    /// state.json from before band passwords) gets a generated one, written to state.json once the saver runs.
    pub fn new(
        data_dir: PathBuf,
        saved: SavedState,
        library: LibraryStore,
        engine: Arc<dyn EngineControl>,
        own_origins: Vec<String>,
    ) -> Self {
        let mut saved = saved;
        let groups = library
            .library()
            .unwrap_or_else(|e| panic!("library.json in {}: {e}", library.root().display()))
            .groups;
        // CORE-API 11, 2026-11-30: an unreadable song or setlist file is skipped, a warn names it and the rest
        // loads; the same problems are remembered so a refresh does not repeat the alert.
        let (catalog, catalog_problems) =
            library.catalog().unwrap_or_else(|e| panic!("library {}: {e}", library.root().display()));
        let mut load_alerts: Vec<Alert> = catalog_problems
            .iter()
            .map(|p| Alert {
                level: AlertLevel::Warn,
                text: format!("The library file {} was skipped: {}", p.path, p.reason),
            })
            .collect();
        // A supervised restart (CORE-API 11, 2026-11-30): the supervisor names the crash code and the time in the
        // environment of the child it started again. A value that is not ours is no alert, never a panic.
        if let Ok(value) = std::env::var(crate::supervise::RESTARTED_ENV) {
            if let Some(text) = crate::supervise::restart_alert(&value) {
                load_alerts.push(Alert { level: AlertLevel::Danger, text });
            }
        }
        let ids: Vec<MusicianId> = saved.musicians.iter().map(|m| m.id.clone()).collect();
        // The device's channel counts, from the engine's device list, so a saved patch that no longer fits the
        // device (a 2-output interface instead of the X32) is refitted now and not found out by the engineer.
        let caps = saved.patch.as_ref().and_then(|p| caps_of(&engine.devices().unwrap_or_default(), &p.device));
        let mut refitted = None;
        let patch = saved.patch.take().and_then(|p| {
            let ctx = RouteCtx { caps, groups: &groups, musicians: &ids };
            let first = routing::load_saved(p.clone(), &ctx);
            let loaded = match (first, routing::refit(&p, &ctx)) {
                (Err(_), Some((fitted, alert))) => {
                    load_alerts.push(alert);
                    routing::load_saved(fitted, &ctx)
                }
                (first, _) => first,
            };
            match loaded {
                Ok((vp, alert)) => {
                    load_alerts.extend(alert);
                    refitted = Some(vp.clone()).filter(|vp| vp.patch() != &p);
                    Some(vp)
                }
                Err(code) => {
                    load_alerts.push(Alert {
                        level: AlertLevel::Danger,
                        text: format!("The saved patch was refused ({code}); set the routing again."),
                    });
                    None
                }
            }
        });
        fill_group_levels(&mut saved, &groups);
        fill_group_mutes(&mut saved, &groups);
        let restore = saved
            .setlist_id
            .clone()
            .zip(saved.setlist_index)
            .filter(|(id, index)| catalog.setlist(id).is_some_and(|s| (*index as usize) < s.items.len()));
        let mut mixes =
            MixState::with_defaults(std::mem::take(&mut saved.mixes), std::mem::take(&mut saved.default_mixes));
        mixes.set_known_sources(known_sources(patch.as_ref(), &groups));
        for m in &saved.musicians {
            let ceiling = saved.safety.for_musician(&m.id).ceiling_db;
            mixes.add(&m.id, ceiling);
        }
        let (band_password, generated) = match saved.band_password.take() {
            Some(p) if wl_core::protocol::is_band_password(&p) => (p.trim().to_string(), false),
            Some(_) => {
                eprintln!("wedgeless: the saved band password is blank or too long; a new one is generated");
                (crate::auth::new_band_password(), true)
            }
            None => (crate::auth::new_band_password(), true),
        };
        let auth = Auth::new(std::mem::take(&mut saved.pins), std::mem::take(&mut saved.tokens), Some(band_password));
        let transport = engine.transport();
        let (midi_tx, midi_rx) = mpsc::unbounded_channel();
        let inner = Inner {
            saved,
            mixes,
            auth,
            seats: Seats::default(),
            confirms: ConfirmBook::new(),
            patch,
            library: Arc::new(library),
            groups,
            catalog: Arc::new(catalog),
            drafts: BTreeMap::new(),
            job: None,
            caps,
            devices: Vec::new(),
            midi_ports: MidiPorts::default(),
            stats: BTreeMap::new(),
            conns: BTreeMap::new(),
            messages: VecDeque::new(),
            audio: BTreeMap::new(),
            audio_gen: 0,
            rtc: None,
            load_alerts,
            catalog_problems: catalog_problems.iter().map(|p| (p.path.clone(), p.reason.clone())).collect(),
            transport,
            last_transport_push: Instant::now(),
            stem_levels: BTreeMap::new(),
            pad_on: false,
            pad_live: None,
            meters_engineer: None,
            meters_phones: None,
            last_hw_refresh: None,
            midi_learning: None,
        };
        let state = AppState {
            data_dir,
            own_origins,
            engine,
            inner: Mutex::new(inner),
            next_conn: AtomicU64::new(1),
            dirty: Notify::new(),
            save_lock: Mutex::new(()),
            catalog_lock: tokio::sync::Mutex::new(()),
            stem_lock: tokio::sync::Mutex::new(()),
            waveform_lock: tokio::sync::Mutex::new(None),
            started: Instant::now(),
            background: OnceLock::new(),
            hw_refreshing: AtomicBool::new(false),
            midi_tx,
            midi_rx: Mutex::new(Some(midi_rx)),
            midi: Mutex::new(None),
            flexasio_path: crate::flexasio::settings_path(),
            midi_learn_ms: AtomicU64::new(MIDI_LEARN_MS),
        };
        if generated || refitted.is_some() {
            // Stored as a permit: the saver writes state.json as soon as it starts.
            state.mark_dirty();
        }
        if let Some(vp) = refitted {
            // The engine started on the patch that did not fit: it gets the refitted one.
            state.engine_fire(EngineCommand::SetPatch(vp));
        }
        if let Some((setlist_id, index)) = restore {
            // The selected setlist and item come back as they were (CORE-API 11).
            let cmd = TransportCmd::Select(SetlistSelect { setlist_id, index: Some(index), item_id: None });
            state.engine_fire(EngineCommand::Transport { cmd, by: "restore".into() });
        }
        state
    }

    /// Binds the WebRTC UDP socket (`rtc.offer`, CORE-API 11, 2026-11-28) and starts the one task that drives
    /// every peer connection. A bind failure is reported and the WebRTC path is off; the rest of the server runs.
    pub fn start_rtc(self: &Arc<Self>, port: u16) {
        match crate::rtc::start(port, self) {
            Ok(service) => {
                println!("wedgeless: WebRTC audio on UDP {}", service.port());
                self.lock().rtc = Some(service);
            }
            Err(e) => eprintln!("wedgeless: WebRTC audio is off: cannot bind UDP {port}: {e}"),
        }
    }

    /// This server's own origins on one door.
    pub(crate) fn door_origins(&self, door: Door) -> Vec<String> {
        self.own_origins.iter().filter(|o| o.to_ascii_lowercase().starts_with(door.scheme())).cloned().collect()
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    /// Milliseconds since this server started (the confirm book's clock).
    pub(crate) fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    pub(crate) fn stage_locked(&self) -> bool {
        self.lock().saved.stage_locked
    }

    /// The saved state as it is now (what state.json holds).
    pub fn snapshot(&self) -> SavedState {
        let g = self.lock();
        let mut s = g.saved.clone();
        s.mixes = g.mixes.all().clone();
        s.default_mixes = g.mixes.defaults().clone();
        s.pins = g.auth.pins();
        s.tokens = g.auth.tokens();
        s.band_password = g.auth.band_password();
        s.patch = g.patch.as_ref().map(|p| p.patch().clone());
        s
    }

    /// Writes state.json now (the debounced saver calls this; so does shutdown).
    pub fn save_now(&self) -> Result<(), persist::PersistError> {
        let _one_writer = lock(&self.save_lock);
        let snapshot = self.snapshot();
        persist::save(&self.data_dir, &snapshot)
    }

    /// Something saved changed: state.json is written within 200 ms.
    pub(crate) fn mark_dirty(&self) {
        self.dirty.notify_one();
    }

    // ---- the engine ----

    /// Sends a command and waits for the engine's answer.
    pub(crate) async fn engine_call(&self, cmd: EngineCommand) -> Result<(), Rejection> {
        let rx = self.engine.send(cmd);
        match tokio::time::timeout(ENGINE_TIMEOUT, rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Err(rej(ErrorCode::DeviceError, "the audio engine is not running")),
            Err(_) => Err(rej(ErrorCode::DeviceError, "the audio engine did not answer")),
        }
    }

    /// Sends a stage command to the engine. A `transport.stop {when: "fade"}` that names no length of its own takes
    /// the show's (`settings.set {player}`), filled in here so the audio thread and its mirror get the same number
    /// (CORE-API 11, 2026-11-30).
    pub(crate) async fn transport_cmd(&self, cmd: TransportCmd, by: String) -> Result<(), Rejection> {
        let cmd = match cmd {
            TransportCmd::Stop(s) if s.when == StopWhen::Fade && s.fade_ms.is_none() => {
                let fade_ms = self.lock().saved.player.fade_ms;
                TransportCmd::Stop(TransportStop { fade_ms: Some(fade_ms), ..s })
            }
            // `transport.go_next` defaults to the show's `player.fade_ms` too (CORE-API 11, 2026-11-30).
            TransportCmd::GoNext(g) if g.fade_ms.is_none() => {
                let fade_ms = self.lock().saved.player.fade_ms;
                TransportCmd::GoNext(TransportGoNext { fade_ms: Some(fade_ms) })
            }
            other => other,
        };
        self.engine_call(EngineCommand::Transport { cmd, by }).await
    }

    /// Sends a command the engine does not refuse (a start-up or patch sync, a fade), without waiting.
    pub(crate) fn engine_fire(&self, cmd: EngineCommand) {
        drop(self.engine.send(cmd));
    }

    // ---- sockets ----

    pub(crate) fn register(&self, session: Session, local: bool) -> (ConnId, mpsc::Receiver<Out>, Arc<Notify>) {
        let id = self.next_conn.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(CONN_QUEUE);
        let kill = Arc::new(Notify::new());
        let entry = ConnEntry {
            tx,
            kill: kill.clone(),
            session,
            local,
            has_state: false,
            offers: Vec::new(),
            waveforms: 0,
            alerted: false,
            seq: 0,
        };
        self.lock().conns.insert(id, entry);
        (id, rx, kill)
    }

    /// One frame for one socket (the reply of a command that ran beside the socket). A closed socket gets nothing.
    pub(crate) fn send_to(&self, id: ConnId, text: String) {
        if let Some(e) = self.lock().conns.get(&id) {
            let _ = e.tx.try_send(Out { text, seq: None });
        }
    }

    /// A socket closed: its seat is freed (playback never stops because a client leaves), so is its musician's
    /// WebRTC audio (CORE-API 11, 2026-11-28), and MIDI learn ends when it is the socket that switched it on
    /// (CORE-API 11, 2026-11-30).
    pub(crate) fn unregister(&self, id: ConnId) {
        let mut learning = false;
        let freed = {
            let mut g = self.lock();
            g.conns.remove(&id);
            if g.midi_learning.is_some_and(|(by, _)| by == id) {
                g.midi_learning = None;
                learning = true;
            }
            let freed = g.seats.leave(id);
            // In the lock that frees the seat: the offer of a phone that takes the seat next is queued after this
            // close, never before it (`RtcService::queue_offer`).
            if let (Some(musician_id), Some(rtc)) = (&freed, &g.rtc) {
                rtc.close(musician_id);
            }
            freed
        };
        if freed.is_some() {
            self.publish(&[Topic::Musicians]);
        }
        if learning {
            self.publish(&[Topic::MidiLearning]);
        }
    }

    /// The session the registry holds for a socket (`None` once it was closed by a takeover or release).
    pub(crate) fn session_of(&self, id: ConnId) -> Option<Session> {
        self.lock().conns.get(&id).map(|e| e.session.clone())
    }

    pub(crate) fn set_session(g: &mut Inner, id: ConnId, session: &Session) {
        if let Some(e) = g.conns.get_mut(&id) {
            e.session = session.clone();
        }
    }

    pub(crate) fn is_local(g: &Inner, id: ConnId) -> bool {
        g.conns.get(&id).is_some_and(|e| e.local)
    }

    /// Closes another socket (takeover, release, removal): it gets no more pushes and its task ends.
    pub(crate) fn kill(g: &mut Inner, id: ConnId) {
        if let Some(e) = g.conns.get_mut(&id) {
            e.kill.notify_one();
            e.session = Session::default();
            e.has_state = false;
        }
    }

    /// Closes a musician's `/audio` socket, if one is open, and its WebRTC peer connection (CORE-API 11,
    /// 2026-11-28: both paths end where the phone's audio ends).
    pub(crate) fn kill_audio(g: &mut Inner, musician_id: &str) {
        if let Some((_, kill)) = g.audio.remove(musician_id) {
            kill.notify_one();
        }
        if let Some(rtc) = &g.rtc {
            rtc.close(musician_id);
        }
    }

    /// A new audio path opens (a `/audio` socket or a WebRTC "audio" channel; CORE-API 11, 2026-11-30): its
    /// generation, and the older path's way to close. One book for both paths, so the newest path is the only one
    /// that says the phone left.
    pub(crate) fn new_audio_generation(g: &mut Inner, musician_id: &str) -> (u64, Arc<Notify>) {
        g.audio_gen += 1;
        let generation = g.audio_gen;
        let kill = Arc::new(Notify::new());
        if let Some((_, old)) = g.audio.insert(musician_id.to_string(), (generation, kill.clone())) {
            old.notify_one();
        }
        (generation, kill)
    }

    /// This path ends: it says the phone left only when it is still the newest one, so a late close never silences
    /// the new phone.
    pub(crate) fn end_audio_generation(g: &mut Inner, musician_id: &str, generation: u64) -> bool {
        let newest = g.audio.get(musician_id).is_some_and(|(current, _)| *current == generation);
        if newest {
            g.audio.remove(musician_id);
        }
        newest
    }

    /// The `state` for a socket (and, for an engineer's first one, the load alerts). Marks the socket as having a
    /// state, under the same lock, so no later `delta` is missed.
    pub(crate) fn state_for(&self, g: &mut Inner, id: ConnId, session: &Session) -> Vec<ServerMsg> {
        let push = self.state_push(g, session);
        let mut out = vec![ServerMsg::State(Box::new(push))];
        let engineer = session.role == Some(Role::Engineer);
        let alerts = g.load_alerts.clone();
        if let Some(e) = g.conns.get_mut(&id) {
            e.has_state = true;
            if engineer && !e.alerted {
                e.alerted = true;
                out.extend(alerts.into_iter().map(ServerMsg::Alert));
            }
        }
        out
    }

    /// The `state` this session may see (CORE-API 5.4, 11): a phone with a mix gets its `sources` and `catalog`; the
    /// leader and the engineer get `catalog` and `group_levels`; the engineer also gets `EngineerState`.
    fn state_push(&self, g: &Inner, session: &Session) -> StatePush {
        let musician = session.musician_id.as_deref().and_then(|id| g.musician(id)).cloned();
        let mix = musician.as_ref().and_then(|m| g.mixes.get(&m.id)).cloned();
        let sources = mix.as_ref().map(|m| g.sources(m));
        let transport = self.engine.transport();
        let setlist = setlist_view(&g.catalog, &transport);
        let stage = matches!(session.role, Some(Role::Engineer | Role::Leader));
        // CORE-API 8 and 11 wave 3: a musician's state carries its own safety settings, so its phone can ramp its own
        // output after a sound gap; the engineer keeps the whole book.
        let safety = match session.role {
            Some(Role::Engineer) => Some(StateSafety::Book(g.saved.safety.clone())),
            _ => musician.as_ref().map(|m| StateSafety::Musician(g.saved.safety.for_musician(&m.id))),
        };
        let engineer = (session.role == Some(Role::Engineer)).then(|| EngineerState {
            mixes: g.mixes.all().clone(),
            strips: g.strips(),
            fx: g.saved.fx.clone(),
            fx_sends: g.saved.fx_sends.clone(),
            patch: g.patch.as_ref().map(|p| p.patch().clone()),
            musicians: g.musician_infos(),
            midi: MidiState { settings: g.saved.midi.clone(), learning: g.midi_learning.is_some() },
            library_path: g.saved.library_path.clone(),
            import_roots: roots::effective(g.saved.import_roots.as_deref(), g.library.root()),
            devices: device_choices(&g.devices),
            midi_ports: g.midi_ports.clone(),
            join: self.join_info(g),
            library_groups: g.groups.clone(),
        });
        StatePush {
            musician,
            mix,
            sources,
            transport,
            setlist,
            ears_faded: g.saved.ears_faded,
            stage_locked: g.saved.stage_locked,
            device: self.engine.device(),
            // The catalog names the song that plays: every joined phone carries it, not only the leader's (CORE-API 11).
            catalog: (stage || session.musician_id.is_some()).then(|| g.catalog.view()),
            group_levels: stage.then(|| g.saved.group_levels.clone()),
            group_mutes: stage.then(|| g.saved.group_mutes.clone()),
            player: stage.then(|| g.saved.player.clone()),
            pads: stage.then(|| g.library.pad_sounds()),
            cue_packs: stage.then(|| g.library.cue_packs()),
            pad: stage.then(|| self.pad_view(g)),
            // The engineer sets a stem's level and keeps it (`tracks.set_stem`, CORE-API 11, 2026-11-30).
            stem_levels: (session.role == Some(Role::Engineer)).then(|| g.stem_levels.clone()),
            safety,
            engineer,
        }
    }

    /// `join`: the phone address on each door for the desk's QR code, the band WiFi name and the band password.
    fn join_info(&self, g: &Inner) -> JoinInfo {
        let candidates = join_candidates(&self.own_origins);
        let picked = g.saved.join_host.as_deref();
        JoinInfo {
            url: join_url(&self.door_origins(Door::Https), picked, &candidates),
            http_url: join_url(&self.door_origins(Door::Plain), picked, &candidates),
            wifi_name: g.saved.wifi_name.clone(),
            band_password: g.auth.band_password(),
            candidates,
        }
    }

    /// The changes `topics` make to one socket's `state`.
    fn changes_for(&self, g: &Inner, session: &Session, topics: &[Topic]) -> Vec<Change> {
        let engineer = session.role == Some(Role::Engineer);
        let leader = session.role == Some(Role::Leader);
        let own = session.musician_id.as_deref();
        let mut out = Vec::new();
        for t in topics {
            match t {
                Topic::Mix(id) => {
                    if own == Some(id.as_str()) {
                        let mix = g.mixes.get(id);
                        out.push(change(vec![key("mix")], mix.map(to_value).unwrap_or(Value::Null)));
                        if let Some(mix) = mix {
                            out.push(change(vec![key("sources")], to_value(&g.sources(mix))));
                        }
                    }
                    if engineer {
                        let v = g.mixes.get(id).map(to_value).unwrap_or(Value::Null);
                        out.push(change(vec![key("mixes"), key(id)], v));
                    }
                }
                Topic::Musicians => {
                    if let Some(id) = own {
                        out.push(change(vec![key("musician")], g.musician(id).map(to_value).unwrap_or(Value::Null)));
                    }
                    if engineer {
                        out.push(change(vec![key("musicians")], to_value(&g.musician_infos())));
                    }
                }
                Topic::EarsFaded => out.push(change(vec![key("ears_faded")], json!(g.saved.ears_faded))),
                Topic::StageLocked => out.push(change(vec![key("stage_locked")], json!(g.saved.stage_locked))),
                Topic::Device => out.push(change(vec![key("device")], to_value(&self.engine.device()))),
                Topic::Setlist => out.push(change(vec![key("setlist")], to_value(&setlist_view(&g.catalog, &g.transport)))),
                Topic::Sources => {
                    if let Some(mix) = own.and_then(|id| g.mixes.get(id)) {
                        out.push(change(vec![key("sources")], to_value(&g.sources(mix))));
                    }
                }
                Topic::GroupLevels if engineer || leader => {
                    out.push(change(vec![key("group_levels")], to_value(&g.saved.group_levels)));
                }
                Topic::GroupMutes if engineer || leader => {
                    out.push(change(vec![key("group_mutes")], to_value(&g.saved.group_mutes)));
                }
                Topic::StemLevels if engineer => {
                    out.push(change(vec![key("stem_levels")], to_value(&g.stem_levels)));
                }
                Topic::Catalog if engineer || leader || own.is_some() => {
                    out.push(change(vec![key("catalog")], to_value(&g.catalog.view())));
                }
                Topic::Player if engineer || leader => {
                    out.push(change(vec![key("player")], to_value(&g.saved.player)));
                    out.push(change(vec![key("cue_packs")], to_value(&g.library.cue_packs())));
                }
                Topic::Pad if engineer || leader => {
                    out.push(change(vec![key("pads")], to_value(&g.library.pad_sounds())));
                    out.push(change(vec![key("pad")], to_value(&self.pad_view(g))));
                }
                // CORE-API 8, 11 wave 3: a musician's own settings follow the engineer's change.
                Topic::Safety if !engineer => {
                    if let Some(id) = own {
                        out.push(change(vec![key("safety")], to_value(&g.saved.safety.for_musician(id))));
                    }
                }
                _ if !engineer => {}
                Topic::Strips(n) => {
                    let v = g.strips().get(n).map(to_value).unwrap_or(Value::Null);
                    out.push(change(vec![key("strips"), key(&n.to_string())], v));
                }
                Topic::Fx => out.push(change(vec![key("fx")], to_value(&g.saved.fx))),
                Topic::FxSends => out.push(change(vec![key("fx_sends")], to_value(&g.saved.fx_sends))),
                Topic::Patch => {
                    out.push(change(vec![key("patch")], to_value(&g.patch.as_ref().map(|p| p.patch()))));
                    // The strips follow the patch's inputs.
                    out.push(change(vec![key("strips")], to_value(&g.strips())));
                }
                Topic::Safety => out.push(change(vec![key("safety")], to_value(&StateSafety::Book(g.saved.safety.clone())))),
                Topic::Midi => {
                    out.push(change(
                        vec![key("midi")],
                        to_value(&MidiState { settings: g.saved.midi.clone(), learning: g.midi_learning.is_some() }),
                    ));
                }
                Topic::MidiLearning => {
                    out.push(change(vec![key("midi"), key("learning")], json!(g.midi_learning.is_some())));
                }
                Topic::LibraryPath => out.push(change(vec![key("library_path")], to_value(&g.saved.library_path))),
                Topic::LibraryGroups => out.push(change(vec![key("library_groups")], to_value(&g.groups))),
                Topic::Devices => out.push(change(vec![key("devices")], to_value(&device_choices(&g.devices)))),
                Topic::MidiPorts => out.push(change(vec![key("midi_ports")], to_value(&g.midi_ports))),
                Topic::Join => out.push(change(vec![key("join")], to_value(&self.join_info(g)))),
                Topic::ImportRoots => out.push(change(
                    vec![key("import_roots")],
                    to_value(&roots::effective(g.saved.import_roots.as_deref(), g.library.root())),
                )),
                Topic::GroupLevels | Topic::GroupMutes | Topic::StemLevels | Topic::Catalog | Topic::Player | Topic::Pad => {}
            }
        }
        out
    }

    /// Sends each socket that has a `state` the `delta` these topics make to it; `seq` rises by 1 per socket.
    pub(crate) fn publish(&self, topics: &[Topic]) {
        if topics.is_empty() {
            return;
        }
        let mut g = self.lock();
        let mut conns = std::mem::take(&mut g.conns);
        for entry in conns.values_mut() {
            if !entry.has_state {
                continue;
            }
            let changes = self.changes_for(&g, &entry.session, topics);
            if changes.is_empty() {
                continue;
            }
            entry.seq += 1;
            let text = encode_server(&ServerMsg::Delta(Delta { seq: entry.seq, changes }));
            let _ = entry.tx.try_send(Out { text, seq: Some(entry.seq) });
        }
        g.conns = conns;
    }

    /// Pushes one frame to every socket with a state that `want` picks.
    fn push_where(&self, g: &Inner, text: &str, want: impl Fn(&ConnEntry) -> bool) {
        for entry in g.conns.values() {
            if entry.has_state && want(entry) {
                let _ = entry.tx.try_send(Out { text: text.to_string(), seq: None });
            }
        }
    }

    /// A fresh `state` for a socket whose role changed under it (role change, PIN change).
    pub(crate) fn push_state(&self, g: &mut Inner, id: ConnId) {
        let Some(session) = g.conns.get(&id).map(|e| e.session.clone()) else { return };
        let msgs = self.state_for(g, id, &session);
        let texts: Vec<String> = msgs.iter().map(encode_server).collect();
        if let Some(e) = g.conns.get(&id) {
            for text in texts {
                let _ = e.tx.try_send(Out { text, seq: None });
            }
        }
    }

    /// An `alert` for the desk (engineer sockets).
    pub(crate) fn alert_engineers(&self, level: AlertLevel, text: impl Into<String>) {
        let msg = encode_server(&ServerMsg::Alert(Alert { level, text: text.into() }));
        let g = self.lock();
        self.push_where(&g, &msg, |e| e.session.role == Some(Role::Engineer));
    }

    /// One frame for every engineer socket with a state (the `import` push).
    pub(crate) fn push_engineers(&self, text: String) {
        let g = self.lock();
        self.push_where(&g, &text, |e| e.session.role == Some(Role::Engineer));
    }

    /// An `alert` for every client.
    fn alert_all(&self, alert: Alert) {
        let msg = encode_server(&ServerMsg::Alert(alert));
        let g = self.lock();
        self.push_where(&g, &msg, |_| true);
    }

    /// Who sent a stage command, for `transport.by`: "Ana (leader)", "Engineer".
    pub(crate) fn by_name(&self, session: &Session) -> String {
        let g = self.lock();
        let name = session.musician_id.as_deref().and_then(|id| g.musician(id)).map(|m| m.name.clone());
        match (session.role, name) {
            (Some(Role::Engineer), Some(n)) => format!("{n} (engineer)"),
            (Some(Role::Engineer), None) => "Engineer".into(),
            (Some(Role::Leader), Some(n)) => format!("{n} (leader)"),
            (_, Some(n)) => n,
            (_, None) => "unknown".into(),
        }
    }

    // ---- shared commands (sockets and MIDI) ----

    /// Applies one mix change to one musician's mix (CORE-API 5.1 / 5.3), sends the whole new mix to the engine and
    /// pushes it. `mix.set_default` changes no audio. The engine's answer is awaited: a mix it refuses is rolled back
    /// (so the desk and the phone never show a level the engine does not play) and its error is the reply.
    pub(crate) async fn apply_mix(
        &self,
        musician_id: &str,
        cmd: &MixCmd,
    ) -> Result<wl_core::mixer::Applied, Rejection> {
        let (applied, before, mix) = {
            let mut g = self.lock();
            if g.musician(musician_id).is_none() {
                return Err(rej(ErrorCode::NotFound, format!("no musician {musician_id:?}")));
            }
            let before = g.mixes.get(musician_id).cloned();
            let applied = g.mixes.apply(musician_id, cmd).map_err(|code| rej(code, mix_error_text(code)))?;
            (applied, before, g.mixes.get(musician_id).cloned())
        };
        if !matches!(cmd, MixCmd::SetDefault) {
            if let Some(mix) = mix {
                let sent = EngineCommand::SetMix { musician_id: musician_id.to_string(), mix: mix.clone() };
                if let Err(r) = self.engine_call(sent).await {
                    // Put this musician's own previous mix back, and only if the mix there is still the one this
                    // request set: a newer change to it won, and no other musician's mix is ever touched.
                    let mut g = self.lock();
                    if g.mixes.get(musician_id) == Some(&mix) {
                        if let Some(before) = before {
                            g.mixes.put(musician_id, before);
                        }
                    }
                    return Err(r);
                }
            }
            self.publish(&[Topic::Mix(musician_id.to_string())]);
        }
        self.mark_dirty();
        Ok(applied)
    }

    /// `tracks.set_group_level` (leader, engineer, MIDI).
    pub(crate) fn set_group_level(&self, level: GroupLevel) -> Result<(), Rejection> {
        {
            let mut g = self.lock();
            if !g.groups.iter().any(|x| x.id == level.group) {
                return Err(rej(ErrorCode::NotFound, format!("no stem group {:?} in library.json", level.group)));
            }
            g.saved.group_levels.insert(level.group.clone(), level.db);
        }
        self.engine_fire(EngineCommand::SetGroupLevel(level));
        self.publish(&[Topic::GroupLevels]);
        self.mark_dirty();
        Ok(())
    }

    /// `tracks.set_group_mute` (leader, engineer, MIDI): silent in the house, the level kept (CORE-API 11, 2026-11-30).
    pub(crate) fn set_group_mute(&self, mute: GroupMute) -> Result<(), Rejection> {
        {
            let mut g = self.lock();
            if !g.groups.iter().any(|x| x.id == mute.group) {
                return Err(rej(ErrorCode::NotFound, format!("no stem group {:?} in library.json", mute.group)));
            }
            g.saved.group_mutes.insert(mute.group.clone(), mute.on);
        }
        self.engine_fire(EngineCommand::SetGroupMute(mute));
        self.publish(&[Topic::GroupMutes]);
        self.mark_dirty();
        Ok(())
    }

    /// `pad.set` (leader, engineer, MIDI; CORE-API 11, 2026-11-30): the settings resolve here (an absent field stays,
    /// `key` is a key name or "follow"), the engine fades and reports the key it plays. `on` is show state, never
    /// saved. A library without the `pads` group: `not_found`.
    pub(crate) fn set_pad(&self, p: PadSet) -> Result<(), Rejection> {
        const PAD_GROUP: &str = "pads";
        let cmd = {
            let mut g = self.lock();
            if !g.groups.iter().any(|x| x.id == PAD_GROUP) {
                return Err(rej(ErrorCode::NotFound, format!("no stem group {PAD_GROUP:?} in library.json")));
            }
            // Every field is checked before one is saved: a refused `pad.set` changes nothing.
            let mut saved = g.saved.pad.clone();
            if let Some(id) = &p.pad_id {
                // One of the sounds `state` lists: a folder of `pads/` with a WAV in it, never a path of its own (`..`
                // would read `pads/../C.wav`) (CORE-API 11, 2026-11-30).
                let id = id.trim();
                if !g.library.pad_sounds().iter().any(|sound| sound.id == id) {
                    return Err(rej(ErrorCode::NotFound, format!("no pad sound {id:?} under pads/")));
                }
                saved.pad_id = Some(id.to_string());
            }
            if let Some(key) = &p.key {
                saved.key = if wl_core::pad::is_follow(key) {
                    wl_core::pad::FOLLOW.to_string()
                } else {
                    wl_core::pad::key_name(key)
                        .ok_or_else(|| rej(ErrorCode::BadMessage, format!("{key:?} is not a key name")))?
                        .to_string()
                };
            }
            match p.db {
                Some(Some(db)) if db > PAD_MAX_DB => {
                    return Err(rej(ErrorCode::BadMessage, format!("the pad's level is null..{PAD_MAX_DB} dB")));
                }
                Some(db) => saved.db = db,
                None => {}
            }
            if let Some(ms) = p.fade_ms {
                if !PAD_FADE_MS.contains(&ms) {
                    return Err(rej(
                        ErrorCode::BadMessage,
                        format!("a pad fade is {}..{} ms", PAD_FADE_MS.start(), PAD_FADE_MS.end()),
                    ));
                }
                saved.fade_ms = ms;
            }
            let (pad_id, key, db, fade_ms) = (saved.pad_id.clone(), saved.key.clone(), saved.db, saved.fade_ms);
            g.saved.pad = saved;
            let on = p.on.unwrap_or(g.pad_on);
            g.pad_on = on;
            EngineCommand::SetPad { on, pad_id, key, db, fade_ms }
        };
        self.engine_fire(cmd);
        self.publish(&[Topic::Pad]);
        self.mark_dirty();
        Ok(())
    }

    /// The pad as the leader's and the engineer's `state` show it (CORE-API 11, 2026-11-30): the settings and what
    /// the engine plays.
    fn pad_view(&self, g: &Inner) -> PadView {
        let (now_key, problem) = g.pad_live.clone().unwrap_or((None, None));
        PadView {
            on: g.pad_on,
            pad_id: g.saved.pad.pad_id.clone(),
            key: g.saved.pad.key.clone(),
            db: g.saved.pad.db,
            fade_ms: g.saved.pad.fade_ms,
            now_key,
            problem,
        }
    }

    /// `midi.learn {on}` (CORE-API 11, 2026-11-30): on starts MIDI learn (again: it restarts the time) and off ends
    /// it. While it is on, MIDI input runs no action and each message is pushed as `midi.input`.
    pub(crate) fn midi_learn(&self, on: bool, id: ConnId) {
        {
            let mut g = self.lock();
            g.midi_learning = on.then(|| {
                let ttl = Duration::from_millis(self.midi_learn_ms.load(Ordering::Relaxed));
                (id, Instant::now() + ttl)
            });
        }
        self.publish(&[Topic::MidiLearning]);
    }

    /// Whether MIDI learn is on; a run past its time is ended here, with the delta (CORE-API 11, 2026-11-30).
    fn midi_learning(&self) -> bool {
        let mut ended = false;
        {
            let mut g = self.lock();
            if g.midi_learning.is_some_and(|(_, deadline)| Instant::now() >= deadline) {
                g.midi_learning = None;
                ended = true;
            }
        }
        if ended {
            self.publish(&[Topic::MidiLearning]);
        }
        self.lock().midi_learning.is_some()
    }

    /// Ends MIDI learn whose time ran out (the push tick, 4 times a second; CORE-API 11, 2026-11-30).
    fn midi_learn_tick(&self) {
        self.midi_learning();
    }

    /// One MIDI input message (MIDI.md 2): mapped with leader rights; the stage lock blocks it; refusals and errors
    /// go to the desk as an `alert`. The MIDI thread feeds this; it is public so tests can play a pedal.
    pub async fn midi_input(&self, msg: MidiIn) {
        // MIDI learn (CORE-API 11, 2026-11-30): while it is on, input runs no action; each message is pushed to the
        // engineers as `midi.input`. A note with velocity 0 is a note off: it is not pushed.
        if self.midi_learning() {
            if matches!(msg, MidiIn::NoteOn { velocity: 0, .. }) {
                return;
            }
            let (number, value) = msg.number_value();
            let push = ServerMsg::MidiInput(MidiInput {
                input: MidiInMsg { kind: msg.kind(), channel: msg.channel(), number, value },
            });
            self.push_engineers(encode_server(&push));
            return;
        }
        let (mapped, locked) = {
            let g = self.lock();
            let transport = self.engine.transport();
            let song = transport
                .song_id
                .as_deref()
                .and_then(|id| g.catalog.song_key(id))
                .and_then(|k| g.catalog.song(k))
                .map(|c| c.song.clone());
            let ctx = MapCtx { transport: &transport, song: song.as_ref() };
            (map_input(&g.saved.midi.map, &msg, &ctx), g.saved.stage_locked)
        };
        let cmd = match mapped {
            None => return,
            Some(Mapped::Alert(text)) => return self.alert_engineers(AlertLevel::Warn, text),
            Some(Mapped::Command(cmd)) => cmd,
        };
        if locked {
            return self.alert_engineers(AlertLevel::Warn, "MIDI: stage control is locked; the pedal was ignored.");
        }
        // The same ranges as the messages (CORE-API 11, 2026-12-01).
        let result = match check_leader_ranges(&cmd) {
            Err(text) => Err(rej(ErrorCode::OutOfRange, text)),
            Ok(()) => match cmd {
                LeaderCmd::Transport(cmd) => self.transport_cmd(cmd, "MIDI".into()).await,
                LeaderCmd::SetGroupLevel(level) => self.set_group_level(level),
                LeaderCmd::SetGroupMute(mute) => self.set_group_mute(mute),
                LeaderCmd::SetPad(p) => self.set_pad(p),
            },
        };
        if let Err(r) = result {
            self.alert_engineers(AlertLevel::Warn, format!("MIDI: {}: {}", r.code, r.message));
        }
    }

    /// Opens the MIDI ports `settings` names, closing the old ones first.
    pub(crate) fn open_midi(&self, settings: &MidiSettings) -> Result<(), MidiIoError> {
        let mut slot = lock(&self.midi);
        *slot = None;
        if settings.in_port.is_none() && settings.out_port.is_none() {
            return Ok(());
        }
        let tx = self.midi_tx.clone();
        let mut io = MidiIo::open(settings, move |m| {
            let _ = tx.send(m);
        })?;
        io.run_cues(self.engine.events(), settings.map.out.clone());
        *slot = Some(io);
        Ok(())
    }

    /// Opens the saved MIDI ports (at start). A missing port is reported, never fatal (MIDI is optional).
    pub fn start_midi(&self) -> Result<(), MidiIoError> {
        let settings = self.lock().saved.midi.clone();
        self.open_midi(&settings)
    }

    /// Sets how long MIDI learn runs (CORE-API 11: 30 s; a test injects a shorter one).
    pub fn set_midi_learn_ttl(&self, ms: u64) {
        self.midi_learn_ms.store(ms, Ordering::Relaxed);
    }

    /// Re-reads the audio devices and MIDI ports off the async threads (at most every 10 s) and pushes changes.
    pub(crate) fn refresh_hardware(&self) {
        let Some(app) = self.background.get().and_then(Weak::upgrade) else { return };
        {
            let g = self.lock();
            if g.last_hw_refresh.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
                return;
            }
        }
        if self.hw_refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        tokio::spawn(async move {
            let engine = app.engine.clone();
            let read = tokio::task::spawn_blocking(move || (engine.devices(), midi_io::list_ports())).await;
            app.hw_refreshing.store(false, Ordering::Release);
            let Ok((devices, ports)) = read else { return };
            let mut topics = Vec::new();
            {
                let mut g = app.lock();
                g.last_hw_refresh = Some(Instant::now());
                match devices {
                    Ok(d) if d != g.devices => {
                        g.devices = d;
                        topics.push(Topic::Devices);
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("wedgeless: listing audio devices failed: {e}"),
                }
                match ports {
                    Ok(p) if p != g.midi_ports => {
                        g.midi_ports = p;
                        topics.push(Topic::MidiPorts);
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("wedgeless: listing MIDI ports failed: {e}"),
                }
            }
            app.publish(&topics);
        });
    }

    // ---- background ----

    /// Starts the saver, the engine event pump, the push tickers and the MIDI input task (once).
    fn start_background(self: &Arc<Self>) {
        if self.background.set(Arc::downgrade(self)).is_err() {
            return;
        }
        let events = self.engine.events();
        spawn_vital(self.clone().saver());
        spawn_vital(self.clone().pump(events));
        spawn_vital(self.clone().ticks());
        if let Some(rx) = lock(&self.midi_rx).take() {
            tokio::spawn(self.clone().midi_task(rx));
        }
        self.refresh_hardware();
    }

    async fn saver(self: Arc<Self>) {
        loop {
            self.dirty.notified().await;
            tokio::time::sleep(SAVE_DEBOUNCE).await;
            let app = self.clone();
            match vital_blocking(move || app.save_now()).await {
                Some(Ok(())) => {}
                Some(Err(e)) => {
                    eprintln!("wedgeless: saving state.json failed: {e}");
                    self.alert_engineers(AlertLevel::Danger, format!("Saving state.json failed: {e}"));
                }
                None => eprintln!("wedgeless: the server is ending: state.json was not saved by this task"),
            }
        }
    }

    async fn midi_task(self: Arc<Self>, mut rx: mpsc::UnboundedReceiver<MidiIn>) {
        while let Some(msg) = rx.recv().await {
            self.midi_input(msg).await;
        }
    }

    async fn pump(self: Arc<Self>, mut events: broadcast::Receiver<EngineEvent>) {
        loop {
            match events.recv().await {
                Ok(event) => self.on_engine_event(event),
                // Events were lost, the last `stopped` may be one of them (no tick pushes a transport that stopped):
                // the clients get what the engine says now.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    self.push_transport(self.engine.transport());
                    self.publish(&[Topic::Device]);
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }

    fn on_engine_event(&self, event: EngineEvent) {
        match event {
            EngineEvent::Transport(info) => self.push_transport(info),
            EngineEvent::Cue { .. } => {}
            EngineEvent::Meters(m) => {
                let mut g = self.lock();
                merge_meters(&mut g.meters_engineer, &m);
                merge_meters(&mut g.meters_phones, &m);
            }
            EngineEvent::Device { info, .. } => {
                self.lock().caps = info.map(|i| DeviceCaps { inputs: i.inputs, outputs: i.outputs });
                self.publish(&[Topic::Device]);
            }
            // The pad's key and problem changed: the desk sees it (CORE-API 11, 2026-11-30).
            EngineEvent::Pad(live) => {
                let face = (live.now_key, live.problem);
                let changed = {
                    let mut g = self.lock();
                    let changed = g.pad_live.as_ref() != Some(&face);
                    if changed {
                        g.pad_live = Some(face);
                    }
                    changed
                };
                if changed {
                    self.publish(&[Topic::Pad]);
                }
            }
            EngineEvent::Alert(alert) => self.alert_all(alert),
        }
    }

    /// A song's `stem_levels` entry goes when it stops being the playing, ready or next one (the row after the playing
    /// one, and every song queued to come next), or the outgoing one of a transition (CORE-API 11, 2026-11-30), and the
    /// engine forgets it too: the song plays its own levels when it comes back (review wave 1, finding 2).
    pub(crate) fn drop_stem_levels(&self, t: &TransportInfo) {
        let mut keep: BTreeSet<SongId> = t.songs_in_use().into_iter().cloned().collect();
        if let Some(next) = self.next_item_song(t) {
            keep.insert(next);
        }
        for entry in &t.queue {
            if let QueueEntry::NextItem { song_id, .. } | QueueEntry::GoNext { song_id, .. } = entry {
                keep.insert(song_id.clone());
            }
        }
        let gone: Vec<SongId> = {
            let mut g = self.lock();
            let gone: Vec<SongId> = g.stem_levels.keys().filter(|id| !keep.contains(*id)).cloned().collect();
            g.stem_levels.retain(|id, _| keep.contains(id));
            gone
        };
        if gone.is_empty() {
            return;
        }
        self.publish(&[Topic::StemLevels]);
        for song_id in gone {
            self.engine_fire(EngineCommand::ClearStemLevels { song_id });
        }
    }

    /// The song of the setlist item after the ready or playing one.
    fn next_item_song(&self, t: &TransportInfo) -> Option<SongId> {
        let g = self.lock();
        let list = t.setlist_id.as_deref().and_then(|id| g.catalog.setlist(id))?;
        list.items.get(t.index? as usize + 1).map(|i| i.song_id.clone())
    }

    /// The `transport` push to every client; a new setlist or item also pushes `setlist`.
    fn push_transport(&self, info: TransportInfo) {
        self.drop_stem_levels(&info);
        let setlist_changed = {
            let mut g = self.lock();
            let changed = g.transport.setlist_id != info.setlist_id || g.transport.index != info.index;
            if info.setlist_id.is_some() && (g.saved.setlist_id != info.setlist_id || g.saved.setlist_index != info.index) {
                g.saved.setlist_id = info.setlist_id.clone();
                g.saved.setlist_index = info.index;
                self.mark_dirty();
            }
            let text = encode_server(&ServerMsg::Transport(info.clone()));
            g.transport = info;
            g.last_transport_push = Instant::now();
            self.push_where(&g, &text, |_| true);
            changed
        };
        if setlist_changed {
            self.publish(&[Topic::Setlist]);
        }
    }

    async fn ticks(self: Arc<Self>) {
        use tokio::time::{interval, MissedTickBehavior};
        let mut transport = interval(Duration::from_millis(250));
        let mut engineer_meters = interval(Duration::from_micros(66_667));
        let mut phone_meters = interval(Duration::from_millis(100));
        let mut stats = interval(Duration::from_secs(1));
        let mut midi_learn = interval(Duration::from_millis(250));
        for i in [&mut transport, &mut engineer_meters, &mut phone_meters, &mut stats, &mut midi_learn] {
            i.set_missed_tick_behavior(MissedTickBehavior::Skip);
        }
        loop {
            tokio::select! {
                _ = transport.tick() => self.transport_tick(),
                _ = engineer_meters.tick() => self.engineer_meters_tick(),
                _ = phone_meters.tick() => self.phone_meters_tick(),
                _ = stats.tick() => self.stats_tick(),
                _ = midi_learn.tick() => self.midi_learn_tick(),
            }
        }
    }

    /// 4 times a second while playing (CORE-API 5.4), unless the engine just pushed one.
    fn transport_tick(&self) {
        let info = self.engine.transport();
        if info.state == TransportState::Stopped {
            return;
        }
        let recent = self.lock().last_transport_push.elapsed() < Duration::from_millis(200);
        if !recent {
            self.push_transport(info);
        }
    }

    /// The engineer's `meters`, 15 Hz (CORE-API 11): the engine's peaks since the last push.
    fn engineer_meters_tick(&self) {
        let mut g = self.lock();
        let Some(m) = g.meters_engineer.take() else { return };
        let push = EngineerMeters {
            inputs: m.inputs,
            groups: m.groups,
            group_sources: m.group_sources,
            stems: m.stems,
            mixes: m.mixes,
            limiter_gr: m.limiter_gr,
        };
        let text = encode_server(&ServerMsg::Meters(MetersPush::Engineer(push)));
        self.push_where(&g, &text, |e| e.session.role == Some(Role::Engineer));
    }

    /// Each phone's `meters` for its own mix only, 10 Hz (CORE-API 11).
    fn phone_meters_tick(&self) {
        let mut g = self.lock();
        let Some(m) = g.meters_phones.take() else { return };
        for entry in g.conns.values() {
            let Some(id) = entry.session.musician_id.as_deref().filter(|_| entry.has_state) else { continue };
            let Some(mix) = g.mixes.get(id) else { continue };
            let sources: BTreeMap<Source, Db> = mix
                .sends
                .keys()
                .filter_map(|s| match s {
                    Source::Input(n) => m.inputs.get(n).map(|db| (s.clone(), *db)),
                    Source::Group(gid) => m.group_sources.get(gid).map(|db| (s.clone(), *db)),
                    other => m.others.get(other).map(|db| (s.clone(), *db)),
                })
                .collect();
            let mix = m.mixes.get(id).copied().unwrap_or([None, None]);
            let text = encode_server(&ServerMsg::Meters(MetersPush::Phone(PhoneMeters { sources, mix })));
            let _ = entry.tx.try_send(Out { text, seq: None });
        }
    }

    /// The engineer's `stats {phones: [...]}`, once a second, from the phones' own reports.
    fn stats_tick(&self) {
        let g = self.lock();
        if g.stats.is_empty() {
            return;
        }
        let push = StatsPush { phones: g.stats.values().cloned().collect() };
        let text = encode_server(&ServerMsg::Stats(push));
        self.push_where(&g, &text, |e| e.session.role == Some(Role::Engineer));
    }
}

/// Human text for a mix refusal.
fn mix_error_text(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::NotFound => "no such musician, or no \"Me\" sources are set",
        ErrorCode::UnknownSource => "that source is not in this mix's patch or library",
        ErrorCode::OutOfRange => "the value is outside its range",
        _ => "refused",
    }
}

/// Routes: `/` and `/desk` (the web app from `web_dist`), `/ws` (`crate::ws::upgrade`), `/audio`
/// (`crate::audio_ws::upgrade`), and the CA certificate download for phones. Handlers read the peer address from
/// `ConnectInfo<SocketAddr>` and the `Door`, which `serve` and `serve_plain` insert for every request. Serve the
/// same router on both doors. Also starts the app's background tasks
/// (state saver, engine events, push tickers, MIDI input), so call it inside a tokio runtime.
pub fn router(app: Arc<AppState>, web_dist: Option<PathBuf>) -> axum::Router {
    app.start_background();
    let api = axum::Router::new()
        .route("/ws", get(ws::upgrade))
        .route("/audio", get(audio_ws::upgrade))
        .route("/ca.crt", get(ca_der))
        .route("/ca.pem", get(ca_pem))
        .with_state(app);
    match web_dist {
        Some(dist) => {
            let (phone, desk) = (dist.join("phone.html"), dist.join("desk.html"));
            api.route("/", get(move || page(phone.clone())))
                .route("/desk", get(move || page(desk.clone())))
                .fallback_service(ServeDir::new(dist))
        }
        None => api.route("/", get(no_web)).route("/desk", get(no_web)),
    }
}

/// One of the two pages, always re-checked by the browser (`no-cache`), so a phone never keeps an old build; the
/// hashed files under `/assets/` keep their own headers (CORE-API 11).
async fn page(path: PathBuf) -> Response {
    match std::fs::read(&path) {
        Ok(bytes) => {
            ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], bytes).into_response()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn no_web() -> Response {
    (StatusCode::NOT_FOUND, "The web app is not built or not given: start wedgeless with --web-dist <web/dist>.").into_response()
}

async fn ca_der(State(app): State<Arc<AppState>>) -> Response {
    // With a certificate of your own (`--tls-cert`) the server has no CA to hand out (CORE-API 11).
    if !tls::own_ca() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match std::fs::read(app.data_dir.join("tls").join(tls::CA_DER)) {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/x-x509-ca-cert"), (header::CACHE_CONTROL, "no-store")], bytes)
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn ca_pem(State(app): State<Arc<AppState>>) -> Response {
    match std::fs::read(app.data_dir.join("tls").join("ca.pem")) {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/x-pem-file"), (header::CACHE_CONTROL, "no-store")], bytes)
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The listener of a door: 0.0.0.0:`port`.
pub async fn bind_door(port: u16) -> Result<tokio::net::TcpListener, ServerError> {
    Ok(tokio::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)).await?)
}

/// Serves `router` over HTTPS on `listener` (tokio-rustls + hyper http1 with upgrades) until the process stops.
pub async fn serve_listener(
    router: axum::Router,
    listener: tokio::net::TcpListener,
    tls: Arc<rustls::ServerConfig>,
) -> Result<(), ServerError> {
    let acceptor = tokio_rustls::TlsAcceptor::from(tls);
    loop {
        let (tcp, peer) = accept(&listener).await;
        let acceptor = acceptor.clone();
        let router = router.clone();
        tokio::spawn(async move {
            let _ = tcp.set_nodelay(true);
            let stream = match tokio::time::timeout(Duration::from_secs(10), acceptor.accept(tcp)).await {
                Ok(Ok(stream)) => stream,
                _ => return,
            };
            serve_connection(stream, peer, Door::Https, router).await;
        });
    }
}

/// The plain HTTP door (CORE-API 11): `router` without TLS on `listener`, for phones with no certificate installed, until
/// the process stops. Nothing on it is encrypted: band WiFi only.
pub async fn serve_plain_listener(router: axum::Router, listener: tokio::net::TcpListener) -> Result<(), ServerError> {
    loop {
        let (tcp, peer) = accept(&listener).await;
        let router = router.clone();
        tokio::spawn(async move {
            let _ = tcp.set_nodelay(true);
            serve_connection(tcp, peer, Door::Plain, router).await;
        });
    }
}

/// The next connection. A failed accept (out of sockets, a reset during accept) is logged and retried: keep serving
/// (never break on Sunday).
async fn accept(listener: &tokio::net::TcpListener) -> (tokio::net::TcpStream, SocketAddr) {
    loop {
        match listener.accept().await {
            Ok(pair) => return pair,
            Err(e) => {
                eprintln!("wedgeless: accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// One HTTP/1.1 connection with WebSocket upgrades; every request carries the peer address and the door.
async fn serve_connection<S>(stream: S, peer: SocketAddr, door: Door, router: axum::Router)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
        req.extensions_mut().insert(ConnectInfo::<SocketAddr>(peer));
        req.extensions_mut().insert(door);
        let router = router.clone();
        async move { tower::ServiceExt::oneshot(router, req).await }
    });
    let _ = hyper::server::conn::http1::Builder::new()
        .timer(hyper_util::rt::TokioTimer::new())
        .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
        .with_upgrades()
        .await;
}
