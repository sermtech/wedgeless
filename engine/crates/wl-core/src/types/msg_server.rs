//! Server to client messages on `/ws`: replies (CORE-API section 3) and pushes (section 5.4).
use super::error::{DeviceErrorReason, ErrorCode};
use super::ids::*;
use super::midi::MidiMsgType;
use super::mix::{FxSends, FxState, Mix, Safety, SafetyBook};
use super::msg_client::RepeatMode;
use super::patch::{DeviceListing, DeviceStatus, ExclusiveMode, Patch};
use super::serde_util::{double_option, int_key_map};
use super::song::{SectionKind, Setlist, SetlistItem, Song, StemGroup, StemLevel, Transition};
use super::source::Source;
use super::state::{MidiPorts, MidiState, Musician, MusicianInfo, Player, Role};
use super::ChainSpec;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One `/ws` text frame from the server: `{"v": 1, "type": ..., ...fields}` (`crate::protocol::encode_server`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServerFrame {
    pub v: u32,
    #[serde(flatten)]
    pub msg: ServerMsg,
}

/// A server message, tagged by `type`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ServerMsg {
    /// Reply to a command that had an id.
    #[serde(rename = "ok")]
    Ok(OkReply),
    #[serde(rename = "error")]
    Error(ErrorReply),
    #[serde(rename = "welcome")]
    Welcome(Welcome),
    #[serde(rename = "state")]
    State(Box<StatePush>),
    #[serde(rename = "delta")]
    Delta(Delta),
    /// On every change and 4 times a second while playing.
    #[serde(rename = "transport")]
    Transport(TransportInfo),
    /// Engineer only.
    #[serde(rename = "stats")]
    Stats(StatsPush),
    /// Peak levels: the engineer's form at 15 Hz, a phone's form (its own mix only) at 10 Hz (CORE-API 11).
    #[serde(rename = "meters")]
    Meters(MetersPush),
    #[serde(rename = "alert")]
    Alert(Alert),
    /// Engineer only, while a `song.import` runs (CORE-API 11, 2026-11-27 desk polish wave).
    #[serde(rename = "import")]
    Import(ImportProgress),
    /// A message for this phone, over the top of its screen (CORE-API 11, 2026-11-27 wave 3).
    #[serde(rename = "message")]
    Message(MessagePush),
    /// A phone has shown the message this socket sent (CORE-API 11, 2026-11-27 wave 3).
    #[serde(rename = "message_seen")]
    MessageSeen(MessageSeenPush),
    /// The last MIDI input while MIDI learn is on, for the desk (CORE-API 11, 2026-11-30).
    #[serde(rename = "midi.input")]
    MidiInput(MidiInput),
    #[serde(rename = "pong")]
    Pong(Pong),
}

/// `{"type":"ok","re":<id>, ...result fields}`. Result fields are absent unless the command returns them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OkReply {
    pub re: i64,
    /// `join`, `pin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// `audio.ticket`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    /// `rtc.offer`: the server's SDP answer (CORE-API 11, 2026-11-28).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdp: Option<String>,
    /// Every mix reply that sets a level: the value applied (may be null = silence).
    #[serde(default, with = "double_option", skip_serializing_if = "Option::is_none")]
    pub applied_db: Option<Db>,
    /// `set_pan` / `mix.set_pan`: the pan applied (CORE-API 11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_pos: Option<f32>,
    /// `musician.add`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub musician_id: Option<MusicianId>,
    /// `song.import`: the draft song; `song.get`: the saved song (CORE-API 11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub song: Option<Box<Song>>,
    /// `song.render_copy`: the new song (CORE-API 11, 2026-11-30 phase 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub song_id: Option<SongId>,
    /// `setlist.get` (CORE-API 11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setlist: Option<Box<Setlist>>,
    /// `song.waveform` (CORE-API 11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waveform: Option<Waveform>,
    /// `song.import`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
    /// `song.import`: true when the draft takes the id of the saved song it was imported from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<bool>,
    /// `library.browse`: the folder listed (null = the list of roots).
    #[serde(default, with = "double_option", skip_serializing_if = "Option::is_none")]
    pub path: Option<Option<String>>,
    /// `library.browse`: the folder above (null = back to the list of roots).
    #[serde(default, with = "double_option", skip_serializing_if = "Option::is_none")]
    pub parent: Option<Option<String>>,
    /// `library.browse`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<BrowseEntry>>,
    /// `song.delete`: the names of the setlists the song was taken out of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setlists: Option<Vec<String>>,
    /// `message.send`: the message, for the `message.seen` that answers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// `message.send`: the musicians it went to (empty when none of them has a phone joined).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Vec<MusicianId>>,
}

/// One folder or ZIP in a `library.browse` listing; `stems` counts the WAV and AIFF files directly in a folder;
/// `song_id` is the saved song imported from it (the same `source.from` in canonical form), else null.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowseEntry {
    pub name: String,
    pub path: String,
    pub kind: BrowseKind,
    pub stems: u32,
    pub song_id: Option<SongId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowseKind {
    Folder,
    Zip,
}

/// A saved song's waveform (`song.waveform`, CORE-API 11): its length and `bins` peaks, each the loudest sample
/// (0..255, 1.0 -> 255) of any stem except click and guide in that equal slice of the song.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waveform {
    pub length_samples: u64,
    pub bins: u32,
    pub peaks: Vec<u8>,
}

/// `import`: progress of a running `song.import`; `stem` is null before the first stem and after the last.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportProgress {
    pub path: String,
    pub state: ImportState,
    pub stem: Option<String>,
    pub index: u32,
    pub total: u32,
    pub percent: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportState {
    Running,
    Done,
    Failed,
}

impl OkReply {
    /// A bare `ok` to command `re`.
    pub fn new(re: i64) -> Self {
        OkReply {
            re,
            token: None,
            ticket: None,
            sdp: None,
            applied_db: None,
            applied_pos: None,
            musician_id: None,
            song_id: None,
            song: None,
            setlist: None,
            waveform: None,
            warnings: None,
            updates: None,
            path: None,
            parent: None,
            entries: None,
            setlists: None,
            message_id: None,
            to: None,
        }
    }
}

/// `{"type":"error","re":<id or null>,"code":...,"message":...}` plus `token` and `outputs` for `needs_confirm` and
/// `reason` for `device_error`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorReply {
    pub re: Option<i64>,
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Vec<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<DeviceErrorReason>,
}

/// `welcome`: role and musician restored from a token, else null.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub server_version: String,
    pub protocol: u32,
    pub musicians: Vec<MusicianInfo>,
    pub role: Option<Role>,
    pub musician_id: Option<MusicianId>,
}

/// `state`: the whole state this client may see. A phone with a mix adds `sources` and its own `safety`; a leader adds
/// `catalog`, `group_levels` and `group_mutes`; the engineer adds those and `EngineerState` (flattened) (CORE-API 5.4,
/// 11).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatePush {
    pub musician: Option<Musician>,
    pub mix: Option<Mix>,
    /// Every source in `mix`, with the engineer's names; present with `mix`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<SourceInfo>>,
    pub transport: TransportInfo,
    pub setlist: SetlistView,
    pub ears_faded: bool,
    pub stage_locked: bool,
    pub device: DeviceStatus,
    /// What the transport can play: the leader's and the engineer's state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<CatalogView>,
    /// House level per stem group: the leader's and the engineer's state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_levels: Option<BTreeMap<GroupId, Db>>,
    /// House mute per stem group: the leader's and the engineer's state (CORE-API 11, 2026-11-30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_mutes: Option<BTreeMap<GroupId, bool>>,
    /// Live stem levels and mutes, by song and stem: what differs from the song. The engineer's state only
    /// (`tracks.set_stem`, CORE-API 11, 2026-11-30); a song's entry is dropped when it stops being the playing, ready
    /// or next one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stem_levels: Option<BTreeMap<SongId, BTreeMap<StemId, StemLevel>>>,
    /// Hearing safety (CORE-API section 8): a musician's own settings, or the engineer's book.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety: Option<StateSafety>,
    /// The show's player settings: the leader's and the engineer's state (CORE-API 11, 2026-11-30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player: Option<Player>,
    /// The pad sounds the library folder offers: the leader's and the engineer's state (CORE-API 11, 2026-11-30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pads: Option<Vec<PadInfo>>,
    /// The cue packs `<library>/cues/` offers, names sorted: the leader's and the engineer's state, so the desk can
    /// pick one (CORE-API 11, 2026-11-30 player phase 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cue_packs: Option<Vec<String>>,
    /// The pad as it plays: the leader's and the engineer's state (CORE-API 11, 2026-11-30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad: Option<PadView>,
    #[serde(flatten)]
    pub engineer: Option<EngineerState>,
}

/// One pad sound of the library folder, `<library>/pads/<id>/` (CORE-API 11, 2026-11-30): its id and the keys it has
/// a WAV for, one of `wl_core::pad::KEYS`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PadInfo {
    pub id: String,
    pub keys: Vec<String>,
}

/// The pad as the engine plays it (CORE-API 11, 2026-11-30): the key that follows the song, and why there is no
/// sound. What `pad.set` set is the server's; this is the engine's answer, pushed to it as a `delta`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PadLive {
    pub now_key: Option<String>,
    pub problem: Option<String>,
}

/// The pad as the leader's and the engineer's `state` (and its deltas) show it (CORE-API 11, 2026-11-30): the settings
/// (`pad.set`; `on` is never saved) and what the engine plays.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PadView {
    pub on: bool,
    pub pad_id: Option<String>,
    /// A key name or `"follow"`.
    pub key: String,
    pub db: Db,
    pub fade_ms: u32,
    /// The key that plays now, once the pad knows the song (null = nothing to play).
    pub now_key: Option<String>,
    /// Why there is no sound, named: a missing or unreadable file, a song without a key.
    pub problem: Option<String>,
}

/// `state.safety` (CORE-API 8, 11 wave 3): one key, two shapes. A musician's `state` carries its own settings, so its
/// phone can ramp its own output after a sound gap; the engineer's carries the whole book.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StateSafety {
    /// `{default: S, <musician_id>: S}`: the engineer's.
    Book(SafetyBook),
    /// `{ceiling_db, safe_start_db, fade_in_ms}`: this musician's own.
    Musician(Safety),
}

/// The fields only the engineer's `state` carries (CORE-API 5.4, 11).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EngineerState {
    pub mixes: BTreeMap<MusicianId, Mix>,
    /// Chain documents by input number.
    #[serde(with = "int_key_map")]
    pub strips: BTreeMap<u32, ChainSpec>,
    pub fx: FxState,
    /// Each input's shared sends into the effects, by input number (CORE-API 11, wave C).
    #[serde(with = "int_key_map")]
    pub fx_sends: BTreeMap<u32, FxSends>,
    pub patch: Option<Patch>,
    pub musicians: Vec<MusicianInfo>,
    /// The saved settings plus `learning` (CORE-API 11, 2026-11-30).
    pub midi: MidiState,
    pub library_path: Option<String>,
    /// The folders `song.import` and `library.browse` may read: the setting, then the library folder (CORE-API 11).
    pub import_roots: Vec<String>,
    /// Audio devices the desk can choose, with how each one's exclusive mode is chosen.
    pub devices: Vec<DeviceChoice>,
    pub midi_ports: MidiPorts,
    /// The addresses phones open (the desk's QR code), the band WiFi and the band password.
    pub join: JoinInfo,
    /// library.json's stem groups.
    pub library_groups: Vec<StemGroup>,
}

/// One device in the engineer state's `devices` (CORE-API 11, 2026-11-27 wave 2): the listing the engine gives, plus
/// how its exclusive mode is chosen (FlexASIO: settable; a WASAPI endpoint: shared only; another driver: its own).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceChoice {
    #[serde(flatten)]
    pub listing: DeviceListing,
    pub exclusive: ExclusiveMode,
}

impl From<&DeviceListing> for DeviceChoice {
    fn from(l: &DeviceListing) -> Self {
        DeviceChoice { listing: l.clone(), exclusive: ExclusiveMode::of(l.driver, &l.name) }
    }
}

/// One source of a phone's mix as its `state.sources` lists it: the engineer's name, role and colour.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceInfo {
    pub source: Source,
    pub name: String,
    pub role: String,
    pub color: Option<String>,
}

/// `catalog`: what the transport can play, without the stems (CORE-API 11).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CatalogView {
    pub songs: Vec<CatalogSongView>,
    pub setlists: Vec<CatalogSetlistView>,
}

/// One saved song in `catalog.songs`; `bpm` is the first tempo entry's.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CatalogSongView {
    pub id: SongId,
    pub title: String,
    pub artist: String,
    pub key: Option<String>,
    pub bpm: Option<f64>,
    pub length_samples: u64,
    pub sections: Vec<CatalogSectionView>,
    /// The song's arrangements with each block's length (CORE-API 11, 2026-11-30 player phase 5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arrangements: Vec<CatalogArrangementView>,
}

/// An arrangement in `catalog.songs[].arrangements`: its blocks in order, each with its section and its length.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogArrangementView {
    pub id: String,
    pub name: String,
    pub blocks: Vec<CatalogArrangementBlockView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogArrangementBlockView {
    pub id: String,
    pub section_id: SectionId,
    /// The block's length in song samples, with its trim and its early offset applied.
    pub length_samples: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSectionView {
    pub id: SectionId,
    pub kind: SectionKind,
    pub label: String,
    pub start_sample: u64,
    pub end_sample: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSetlistView {
    pub id: SetlistId,
    pub name: String,
}

/// `join` in the engineer's state (CORE-API 11): the phone address on the HTTPS door (`url`) and on the plain HTTP
/// door (`http_url`), the band WiFi name and the band password (both `settings.set`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinInfo {
    pub url: String,
    pub http_url: String,
    pub wifi_name: Option<String>,
    pub band_password: Option<String>,
    /// The PC's LAN addresses, best first (the adapter with the default route; VPN, Tailscale, Hyper-V, WSL and
    /// VirtualBox adapters last); the engineer picks one with `settings.set {join_host}` (CORE-API 11).
    #[serde(default)]
    pub candidates: Vec<String>,
}

/// `state.setlist`: `{id, index, items}`; id and index are null with no setlist loaded.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetlistView {
    pub id: Option<SetlistId>,
    pub index: Option<u32>,
    pub items: Vec<SetlistItem>,
}

/// The `transport` push, also `state.transport`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TransportInfo {
    pub state: TransportState,
    pub song_id: Option<SongId>,
    pub setlist_id: Option<SetlistId>,
    pub index: Option<u32>,
    /// The id of the playing or ready setlist item (SONG-PACKAGE 5); null for a cued song.
    pub item_id: Option<String>,
    /// Song position, samples at 48 kHz.
    pub position: u64,
    pub section_id: Option<SectionId>,
    /// Bar 1 is the first downbeat; a pickup has bar <= 0.
    pub bar: i32,
    /// 1-based inside the bar.
    pub beat: u32,
    /// The queued jump / stop / next item (CORE-API 11, 2026-11-30: kept for one release, filled as before).
    pub pending: Option<Pending>,
    /// Every queued action, in the order the entries will happen (CORE-API 11, 2026-11-30).
    pub queue: Vec<QueueEntry>,
    /// The repeat that runs, if any.
    pub repeat: Option<RepeatInfo>,
    /// The transition that runs: the old song fading out beside this one (CORE-API 11, 2026-11-30).
    pub transition: Option<TransitionInfo>,
    /// The block of the item's arrangement that plays (CORE-API 11, 2026-11-30 player phase 5); null without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<BlockInfo>,
    /// Where the playhead is in arrangement time, and how long the arrangement is; null without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arr_position: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arr_length: Option<u64>,
    /// The click on its own while nothing plays (CORE-API 11, 2026-11-30 player phase 3): its tempo and bar length;
    /// null when the click does not run. `bar` and `beat` are its grid's then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click: Option<ClickInfo>,
    /// The start waits for its audio (CORE-API 11, 2026-11-30): nothing of it has begun and `position` stands still.
    #[serde(default, skip_serializing_if = "super::serde_util::is_false")]
    pub waiting: bool,
    /// Who sent the last accepted command, e.g. "Ana (leader)".
    pub by: Option<String>,
}

/// The click on its own (CORE-API 11, 2026-11-30 player phase 3).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClickInfo {
    /// Beats per minute, 20..300.
    pub bpm: f64,
    /// Beats to a bar, 2..12 (the accent is on beat 1).
    pub beats: u32,
}

/// The block of the item's arrangement that plays (CORE-API 11, 2026-11-30 player phase 5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockInfo {
    pub id: String,
    /// 0-based among the arrangement's blocks.
    pub index: u32,
    pub count: u32,
}

impl TransportInfo {
    /// Every song audio is coming from or will: the playing (or ready) one and the outgoing one of a transition
    /// (CORE-API 11, 2026-11-30). A save, a delete or an import of one of them is `busy`.
    pub fn songs_in_use(&self) -> Vec<&SongId> {
        let mut out: Vec<&SongId> = self.song_id.iter().collect();
        if let Some(from) = self.transition.as_ref().map(|t| &t.from_song_id) {
            if !out.contains(&from) {
                out.push(from);
            }
        }
        out
    }
}

/// The transition that runs: the outgoing song fading out beside the playing one (CORE-API 11, 2026-11-30).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransitionInfo {
    pub kind: Transition,
    /// The song that is on its way out.
    pub from_song_id: SongId,
    /// The transition's length still to run.
    pub ms_left: u32,
}

/// One `transport.queue` entry: `{id, type, by, bars_left, ...}` (CORE-API 11, 2026-11-30).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum QueueEntry {
    Jump {
        /// A number that only grows: the machine's queue counter.
        id: u64,
        /// Who pressed it.
        by: Option<String>,
        /// Whole bars until it happens: 0 in the last bar, null when it is not known.
        bars_left: Option<i32>,
        section_id: SectionId,
        at_sample: u64,
    },
    Stop {
        id: u64,
        by: Option<String>,
        bars_left: Option<i32>,
        at_sample: u64,
    },
    /// The next setlist item (set while playing; never cuts the song).
    NextItem {
        id: u64,
        by: Option<String>,
        bars_left: Option<i32>,
        index: u32,
        item_id: String,
        song_id: SongId,
    },
    /// `transport.go_next`: a crossfade to this item at the next bar line (CORE-API 11, 2026-11-30).
    GoNext {
        id: u64,
        by: Option<String>,
        bars_left: Option<i32>,
        item_id: String,
        song_id: SongId,
    },
    /// The tracks fade out and then the transport stops.
    FadeOut {
        id: u64,
        by: Option<String>,
        bars_left: Option<i32>,
        /// The fade's own length still to run (CORE-API 11, 2026-11-30).
        ms_left: u32,
    },
}

impl QueueEntry {
    /// The entry's own id.
    pub fn id(&self) -> u64 {
        match self {
            QueueEntry::Jump { id, .. }
            | QueueEntry::Stop { id, .. }
            | QueueEntry::NextItem { id, .. }
            | QueueEntry::GoNext { id, .. }
            | QueueEntry::FadeOut { id, .. } => *id,
        }
    }
}

/// `transport.repeat`: the repeat that runs (CORE-API 11, 2026-11-30).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RepeatInfo {
    pub section_id: SectionId,
    /// `once` or `keep`; a loop and a vamp show as `keep` (`off` is never shown).
    pub mode: RepeatMode,
    /// How many times the section has been played since the repeat began: 1 in the first pass.
    pub passes: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportState {
    #[default]
    Stopped,
    CountIn,
    Playing,
    Looping,
    Vamping,
    /// Only the click runs: nothing plays, after a `click_on` item or `transport.click` (CORE-API 11, 2026-11-30
    /// player phase 3).
    Click,
}

/// `transport.pending`: what is queued and the song position it happens at (CORE-API 11: `jump`, `loop`, `stop`,
/// `next_item`, `vamp_exit`, `fade_out`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Pending {
    Jump { section_id: SectionId, at_sample: u64 },
    /// A loop or a vamp repeats `section_id` at its end, `at_sample`.
    Loop { section_id: SectionId, at_sample: u64 },
    Stop { at_sample: u64 },
    /// The next setlist item (set while playing; never cuts the song).
    NextItem { index: u32, item_id: String, song_id: SongId },
    /// Vamp off: the vamp on `section_id` ends at its end, `at_sample`, and play goes on.
    VampExit { section_id: SectionId, at_sample: u64 },
    /// Every stem of the song is fading to silence, then the transport stops (CORE-API 11, 2026-11-27 wave 2);
    /// `by` is who pressed it and `ms_left` the fade's own length still to run (2026-11-30).
    FadeOut {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        ms_left: u32,
    },
}

/// `delta`: `seq` rises by 1 per socket; a client that sees a gap sends `hello` again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Delta {
    pub seq: u64,
    pub changes: Vec<Change>,
}

/// One change: the path of keys into `state` and the new value there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub path: Vec<PathKey>,
    pub value: serde_json::Value,
}

/// A key into `state`: an object key or an array index.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PathKey {
    Index(u64),
    Key(String),
}

/// `stats` (engineer): one entry per phone. The `phones` field name is our reading (CORE-API 5.4 says "per phone").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatsPush {
    pub phones: Vec<PhoneStats>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PhoneStats {
    pub musician_id: MusicianId,
    pub buffer_ms: f32,
    pub underruns: u64,
    pub lost: u64,
    pub rtt_ms: f32,
    pub output_latency_ms: Option<f32>,
    /// The phone's own ear delay (CORE-API 11, 2026-11-27 wave 3): null while it has no figure.
    pub latency_ms: Option<f32>,
    /// The path its audio arrives on, `websocket` or `webrtc` (CORE-API 11, 2026-11-28): null while it reports none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    /// Milliseconds on the server clock.
    pub last_seen: u64,
}

/// `meters` (CORE-API 11): peak levels in dBFS (null = silence) since the last push.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MetersPush {
    Engineer(EngineerMeters),
    Phone(PhoneMeters),
}

/// The engineer's meters, 15 Hz.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EngineerMeters {
    /// After each input strip, by input number.
    #[serde(with = "int_key_map")]
    pub inputs: BTreeMap<u32, Db>,
    /// Each stem group in the house: after its house level and mute (CORE-API 11, 2026-11-30).
    pub groups: BTreeMap<GroupId, Db>,
    /// Each stem group in the ears: every stem of the group, before the house level and mute.
    pub group_sources: BTreeMap<GroupId, Db>,
    /// Each stem of the playing song, after its level (`tracks.set_stem`, CORE-API 11, 2026-11-30).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stems: BTreeMap<StemId, Db>,
    /// Each musician's mix, [left, right].
    pub mixes: BTreeMap<MusicianId, [Db; 2]>,
    /// Each musician's limiter gain reduction, dB.
    pub limiter_gr: BTreeMap<MusicianId, f32>,
}

/// A phone's meters for its own mix only, 10 Hz.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PhoneMeters {
    /// Each source of the mix.
    pub sources: BTreeMap<Source, Db>,
    /// The mix, [left, right].
    pub mix: [Db; 2],
}

/// `alert`, e.g. "device lost", "click is patched to the house on out 9".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alert {
    pub level: AlertLevel,
    pub text: String,
}

/// `message` (CORE-API 11, 2026-11-27 wave 3): `from` is "Engineer" or the leader's name with " (leader)".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagePush {
    pub message_id: String,
    pub from: String,
    pub text: String,
}

/// `message_seen`: the phone that has shown the message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSeenPush {
    pub message_id: String,
    pub musician_id: MusicianId,
}

/// `midi.input` (CORE-API 11, 2026-11-30): one MIDI input message while MIDI learn is on. The message sits in
/// `input`: the frame's own `type` key is the message name, so the kind cannot share it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiInput {
    pub input: MidiInMsg,
}

/// One MIDI input message: `type` is note_on | cc | pc; `number` is null for a program change; `value` is the
/// velocity, the CC value or the program.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiInMsg {
    #[serde(rename = "type")]
    pub kind: MidiMsgType,
    pub channel: u8,
    pub number: Option<u8>,
    pub value: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertLevel {
    Info,
    Warn,
    Danger,
}

/// `pong`: `t_server_us` is the server's monotonic clock, the same clock as packet capture times.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pong {
    /// The `ping`'s number, unchanged (an integer stays an integer, a fraction keeps its digits).
    pub t_client: serde_json::Number,
    pub t_server_us: u64,
}

