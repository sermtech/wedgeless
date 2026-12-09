//! Client to server messages on `/ws` (CORE-API sections 3 and 5.1-5.3). Every message type has its own payload
//! struct, so the same struct serves the wire, the MIDI map (MIDI.md 2) and the engine commands (wl-audio).
use super::ids::*;
use super::midi::MidiMap;
use super::mix::{BufferMode, Tone};
use super::patch::{Device, Patch};
use super::serde_util::double_option;
use super::song::{Setlist, Song, StemGroup};
use super::source::{FxKind, Source};
use super::state::{PlayerSet, Role};
use super::ParamValue;
use serde::{Deserialize, Serialize};

/// One `/ws` text frame from a client: `{"v": 1, "type": "<name>", "id": <int, optional>, ...fields}`. Parsing this
/// type checks shapes only; `crate::protocol::decode_client` adds the envelope and range rules and the error codes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClientFrame {
    pub v: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    #[serde(flatten)]
    pub msg: ClientMsg,
}

/// Which table of CORE-API section 5 a message is in. Permissions (role, stage lock) are decided from this by the
/// server's auth module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MsgClass {
    /// 5.1 session messages any socket may send: hello, ping, join, pin, leave, audio.ticket, stats, and the
    /// `message.seen` answer of a phone.
    Session,
    /// 5.1 own-mix messages: a joined musician changes ONLY its own mix.
    OwnMix,
    /// 5.2 stage control: leader or engineer; obeys the stage lock (leader and MIDI only).
    Stage,
    /// Read-only messages a joined musician, a leader or the engineer may send whatever the stage lock, because
    /// reading is not stage control (a song's waveform, which every phone's strip shows).
    Look,
    /// Messages to phones (CORE-API 11, 2026-11-27 wave 3): the engineer or the leader, whatever the stage lock,
    /// because a message is not stage control. Never saved.
    Message,
    /// 5.3 desk: engineer only.
    Desk,
}

macro_rules! client_msgs {
    ($( $(#[$meta:meta])* $wire:literal => $variant:ident($payload:ty) : $class:ident, )*) => {
        /// A client message, tagged by `type` with the exact dotted names of CORE-API section 5.
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(tag = "type")]
        pub enum ClientMsg {
            $( $(#[$meta])* #[serde(rename = $wire)] $variant($payload), )*
        }

        /// Every client `type`; anything else gets `unknown_type` and the connection stays open.
        pub const CLIENT_TYPES: &[&str] = &[$($wire),*];

        impl ClientMsg {
            /// The wire `type`.
            pub fn type_name(&self) -> &'static str {
                match self { $( ClientMsg::$variant(_) => $wire, )* }
            }

            /// The CORE-API 5 table this message is in.
            pub fn class(&self) -> MsgClass {
                match self { $( ClientMsg::$variant(_) => MsgClass::$class, )* }
            }
        }
    };
}

client_msgs! {
    // 5.1 phone (musician)
    /// Reply `welcome`.
    "hello" => Hello(Hello): Session,
    /// Reply `pong`; every 2 s.
    "ping" => Ping(Ping): Session,
    /// Reply `ok {token}` then `state`; `busy` if the seat is held and no token; without a valid musician token the
    /// band password: `password_wrong`, `pin_locked` (CORE-API 11).
    "join" => Join(Join): Session,
    /// Reply `ok {token}`, `pin_wrong`, `pin_locked`.
    "pin" => Pin(Pin): Session,
    /// Reply `ok {}`: the seat is freed at once and the socket stays open, not joined (CORE-API 11).
    "leave" => Leave(Empty): Session,
    /// Reply `ok {ticket}` (single use, 30 s, bound to this musician) for `/audio`.
    "audio.ticket" => AudioTicket(Empty): Session,
    /// Reply `ok {sdp}`: audio over a WebRTC data channel instead of `/audio` (CORE-API 11, 2026-11-28).
    "rtc.offer" => RtcOffer(RtcOffer): Session,
    /// Reply carries `applied_db`.
    "set_send" => SetSend(SetSend): OwnMix,
    "set_mute" => SetMute(SetMute): OwnMix,
    "set_pan" => SetPan(SetPan): OwnMix,
    /// Applied before the limiter; reply `applied_db`.
    "set_master" => SetMaster(SetMaster): OwnMix,
    "set_me" => SetMe(SetMe): OwnMix,
    /// `not_found` when no "Me" sources are set.
    "more_me" => MoreMe(MoreMe): OwnMix,
    "set_tone" => SetTone(SetTone): OwnMix,
    "set_buffer" => SetBuffer(SetBuffer): OwnMix,
    /// Restores this musician's default mix ("Engineer's mix", CORE-API 11).
    "reset_mix" => ResetMix(Empty): OwnMix,
    /// Every 1 s.
    "stats" => Stats(StatsReport): Session,
    // 5.2 leader (stage control)
    "transport.play" => TransportPlay(TransportPlay): Stage,
    "transport.cue" => TransportCue(TransportCue): Stage,
    "transport.stop" => TransportStop(TransportStop): Stage,
    /// The tracks fading out come back to full, then the song plays on (CORE-API 11, 2026-11-30).
    "transport.unfade" => TransportUnfade(Empty): Stage,
    "transport.jump" => TransportJump(TransportJump): Stage,
    "transport.loop" => TransportLoop(TransportLoop): Stage,
    "transport.vamp" => TransportVamp(TransportVamp): Stage,
    /// The playhead moves to `position` at once, with the jump splice (CORE-API 11).
    "transport.seek" => TransportSeek(TransportSeek): Stage,
    /// Drops a queued jump, stop or next item; a fade out is `busy` (CORE-API 11, 2026-11-30).
    "transport.cancel" => TransportCancel(TransportCancel): Stage,
    /// `keep` repeats the section until off, `once` one more pass, `off` lets it end (CORE-API 11, 2026-11-30).
    "transport.repeat" => TransportRepeat(TransportRepeat): Stage,
    /// A crossfade to the next item at the next bar line (CORE-API 11, 2026-11-30).
    "transport.go_next" => TransportGoNext(TransportGoNext): Stage,
    /// The click on its own, stopped only (CORE-API 11, 2026-11-30 player phase 3).
    "transport.click" => TransportClick(TransportClick): Stage,
    "setlist.select" => SetlistSelect(SetlistSelect): Stage,
    "setlist.next" => SetlistNext(Empty): Stage,
    "setlist.prev" => SetlistPrev(Empty): Stage,
    "tracks.set_group_level" => TracksSetGroupLevel(GroupLevel): Stage,
    "tracks.set_group_mute" => TracksSetGroupMute(GroupMute): Stage,
    // 5.2 leader and 5.3 engineer: the pad (CORE-API 11, 2026-11-30).
    "pad.set" => PadSet(PadSet): Stage,
    // 5.3 engineer: the live levels of one song's stems (CORE-API 11, 2026-11-30).
    "tracks.set_stem" => TracksSetStem(StemSet): Desk,
    "tracks.keep_stems" => TracksKeepStems(StemsKeep): Desk,
    "tracks.reset_stems" => TracksResetStems(StemsReset): Desk,
    // 5.2 leader and 5.3 engineer: messages to a phone (CORE-API 11, 2026-11-27 wave 3)
    /// Reply `ok {message_id, to}`; pushes `message` to each phone it went to.
    "message.send" => MessageSend(MessageSend): Message,
    /// Sends nothing; the server pushes `message_seen` to the socket that sent the message (an old or unknown id is
    /// ignored with `ok`).
    "message.seen" => MessageSeen(MessageSeen): Session,
    // 5.3 engineer (desk)
    "mix.set_send" => MixSetSend(MixSetSend): Desk,
    "mix.set_mute" => MixSetMute(MixSetMute): Desk,
    "mix.set_pan" => MixSetPan(MixSetPan): Desk,
    "mix.set_master" => MixSetMaster(MixSetMaster): Desk,
    "mix.set_me" => MixSetMe(MixSetMe): Desk,
    "mix.set_tone" => MixSetTone(MixSetTone): Desk,
    /// Saves the musician's current mix as its default (CORE-API 11).
    "mix.set_default" => MixSetDefault(MusicianRef): Desk,
    "strip.set" => StripSet(StripSet): Desk,
    "strip.activity" => StripActivity(StripActivity): Desk,
    /// The shared send of an input into an effect, null..+6 dB (CORE-API 11).
    "strip.set_fx_send" => StripSetFxSend(StripFxSend): Desk,
    "fx.set" => FxSet(FxSet): Desk,
    /// May return `needs_confirm {token, outputs}`.
    "routing.set" => RoutingSet(RoutingSet): Desk,
    "routing.confirm" => RoutingConfirm(RoutingConfirm): Desk,
    "safety.set" => SafetySet(SafetySet): Desk,
    "house.set_delay" => HouseSetDelay(HouseSetDelay): Desk,
    "fade_all_ears" => FadeAllEars(Empty): Desk,
    "unfade_all_ears" => UnfadeAllEars(Empty): Desk,
    "solo.set" => SoloSet(SoloSet): Desk,
    "stage.lock" => StageLock(StageLock): Desk,
    /// Reply `ok {musician_id}`.
    "musician.add" => MusicianAdd(MusicianAdd): Desk,
    "musician.rename" => MusicianRename(MusicianRename): Desk,
    "musician.remove" => MusicianRemove(MusicianRef): Desk,
    "musician.set_role" => MusicianSetRole(MusicianSetRole): Desk,
    "musician.release" => MusicianRelease(MusicianRef): Desk,
    "pins.set" => PinsSet(PinsSet): Desk,
    "device.select" => DeviceSelect(DeviceSelect): Desk,
    /// Reply `ok {song, warnings}`: a draft song.
    "song.import" => SongImport(SongImport): Desk,
    /// Reply `ok {song_id}` of the new song when it is done (CORE-API 11, 2026-11-30 phase 6).
    "song.render_copy" => SongRenderCopy(SongRenderCopy): Desk,
    /// Stops the running render job and removes what it wrote (CORE-API 11, 2026-11-30 phase 6).
    "song.render_cancel" => SongRenderCancel(SongRenderCancel): Desk,
    /// `needs_review` while any stem has no role.
    "song.save" => SongSave(SongSave): Desk,
    "setlist.save" => SetlistSave(SetlistSave): Desk,
    "setlist.delete" => SetlistDelete(SetlistDelete): Desk,
    "library.set_path" => LibrarySetPath(LibrarySetPath): Desk,
    "library.set_groups" => LibrarySetGroups(LibrarySetGroups): Desk,
    "midi.set" => MidiSet(MidiSet): Desk,
    /// MIDI learn (CORE-API 11, 2026-11-30): on starts (or restarts) it, off ends it.
    "midi.learn" => MidiLearn(MidiLearn): Desk,
    /// Reply `ok {song}`: a saved song (CORE-API 11).
    "song.get" => SongGet(SongGet): Desk,
    /// Reply `ok {waveform}`: a saved song's waveform (CORE-API 11, leader and engineer).
    "song.waveform" => SongWaveform(SongWaveform): Look,
    /// Reply `ok {setlist}` (CORE-API 11).
    "setlist.get" => SetlistGet(SetlistGet): Desk,
    /// Desk settings (CORE-API 11): the band WiFi name (`join.wifi_name`) and the band password (`join.band_password`).
    "settings.set" => SettingsSet(SettingsSet): Desk,
    /// Reply `ok {path, parent, entries}` (CORE-API 11, 2026-11-27 desk polish wave).
    "library.browse" => LibraryBrowse(LibraryBrowse): Desk,
    /// Reply `ok {setlists}`: the saved setlists the song was taken out of.
    "song.delete" => SongDelete(SongDelete): Desk,
}

/// A message with no fields (`audio.ticket`, `setlist.next`, `fade_all_ears`, ...); also `args: {}` in the MIDI map.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Empty {}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub client: ClientInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    pub app: String,
    pub version: String,
    pub ua: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ping {
    /// Milliseconds on the client's clock. Browsers' clocks carry a fraction (`performance.now()`), so any JSON
    /// number is taken and echoed unchanged in the `pong` (CORE-API 11, UI fix wave).
    pub t_client: serde_json::Number,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Join {
    pub musician_id: MusicianId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The band password (CORE-API 11): needed when one is set and `token` is not this musician's live token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    /// `leader` or `engineer`.
    pub role: Role,
    pub pin: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetSend {
    pub source: Source,
    /// null..+10.
    pub db: Db,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetMute {
    pub source: Source,
    pub on: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetPan {
    pub source: Source,
    /// -1..1.
    pub pos: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetMaster {
    /// null..0.
    pub db: Db,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetMe {
    pub sources: Vec<Source>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoreMe {
    /// +1 or -1.
    pub step: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetTone {
    pub tone: Tone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetBuffer {
    pub mode: BufferMode,
}

/// A WebRTC offer: the SDP the phone made, whose data channel labelled "audio" (unordered, no retransmits) carries
/// its mix (CORE-API 11, 2026-11-28).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RtcOffer {
    pub sdp: String,
}

/// The phone's `stats`, every 1 s. `output_latency_ms` is the browser's estimate, marked unreliable.
/// `latency_ms` is the phone's own ear delay (CORE-API 11, 2026-11-27 wave 3); an old phone omits it.
/// `transport` is the path its audio arrives on, `websocket` or `webrtc` (CORE-API 11, 2026-11-28); an old phone
/// omits it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatsReport {
    pub buffer_ms: f32,
    pub target_ms: f32,
    pub underruns: u64,
    pub late: u64,
    pub lost: u64,
    pub played: u64,
    pub rtt_ms: f32,
    pub output_latency_ms: Option<f32>,
    pub latency_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportPlay {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_section: Option<SectionId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportCue {
    pub song_id: SongId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_section: Option<SectionId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportStop {
    pub when: StopWhen,
    /// The fade's own length, 500..15000 ms; absent = the show's `player.fade_ms`, which the server fills in. Only a
    /// `when: "fade"` takes it (`bad_message` otherwise; CORE-API 11, 2026-11-30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_ms: Option<u32>,
}

/// Where a stop's 50 ms ramp starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopWhen {
    Now,
    Bar,
    SectionEnd,
    /// Every stem of the song fades out over its own length, then the transport stops (CORE-API 11, 2026-11-27 wave 2).
    Fade,
}

/// `transport.jump`: exactly one of a section and an arrangement block (CORE-API 11, 2026-11-30 player phase 5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportJump {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_id: Option<SectionId>,
    /// While an arrangement plays: the block to jump to (its id, in the item's arrangement).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<String>,
    pub at: JumpAt,
}

/// The line a jump waits for (SONG-PACKAGE section 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JumpAt {
    Bar,
    Beat,
    Now,
    /// The end of the section that plays; in no section: the next section's start, else the song's end, and it ends
    /// the repeat that runs (CORE-API 11, 2026-11-30).
    SectionEnd,
}

/// `transport.cancel` (CORE-API 11, 2026-11-30): drops the queue entry `queue_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportCancel {
    pub queue_id: u64,
}

/// `transport.repeat` (CORE-API 11, 2026-11-30).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportRepeat {
    pub mode: RepeatMode,
    /// Default: the section that plays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_id: Option<SectionId>,
}

/// How a section repeats: `keep` until off, `once` one more pass, `off` lets it end and plays on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatMode {
    Off,
    Once,
    Keep,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportLoop {
    pub section_id: SectionId,
    pub on: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportVamp {
    /// `false` = exit at the end of the current section.
    pub on: bool,
}

/// `transport.seek` (CORE-API 11): playing only, else `not_playing`; a song position, or the arrangement position
/// while an arrangement plays (exactly one).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportSeek {
    /// Song position, samples at 48 kHz; clamped to the song.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u64>,
    /// Position in arrangement time, samples; clamped to the arrangement (CORE-API 11, 2026-11-30 player phase 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arr_position: Option<u64>,
}

/// `transport.go_next` (CORE-API 11, 2026-11-30): a crossfade to the next item at the next bar line of the playing
/// song.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportGoNext {
    /// 500..15000; absent = the show's `player.fade_ms`, which the server fills in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_ms: Option<u32>,
}

/// `transport.click` (CORE-API 11, 2026-11-30 player phase 3): the click on its own. `on: false` stops it; `bpm`
/// and `beats` start it with that tempo and bar length and change it while it runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TransportClick {
    pub on: bool,
    /// 20..300; absent = the click keeps its tempo (the default 120 when it starts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm: Option<f64>,
    /// 2..12 beats to a bar; absent = the click keeps its bar length (the default 4 when it starts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beats: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetlistSelect {
    pub setlist_id: SetlistId,
    /// 0-based; exactly one of `index` and `item_id` names the item (CORE-API 11, 2026-11-30). A MIDI Program Change
    /// sends `index`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    /// The item's id (SONG-PACKAGE 5), which never changes: rows may move around it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
}

/// `tracks.set_group_level`: the house level of a stem group, null..+6 dB.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GroupLevel {
    pub group: GroupId,
    pub db: Db,
}

/// `tracks.set_group_mute` (CORE-API 11, 2026-11-30): silent in the house, the level kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupMute {
    pub group: GroupId,
    pub on: bool,
}

/// `tracks.set_stem` (engineer; CORE-API 11, 2026-11-30): the level and mute of one stem, before its group, so it
/// changes the ears and the house alike. At least one of the two; `db` null = silence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StemSet {
    pub song_id: SongId,
    pub stem_id: StemId,
    /// 0..+10 dB; absent = unchanged.
    #[serde(default, with = "double_option", skip_serializing_if = "Option::is_none")]
    pub db: Option<Db>,
    /// Absent = unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute: Option<bool>,
}

/// `pad.set` (leader and engineer, stage lock; CORE-API 11, 2026-11-30): the pad's sound, key, level and fade. An
/// absent field stays as it is; `key` is a key name or `"follow"` (`wl_core::pad`), `db` null..0 and `fade_ms`
/// 500..15000.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PadSet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pad_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, with = "double_option", skip_serializing_if = "Option::is_none")]
    pub db: Option<Db>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_ms: Option<u32>,
}

/// `tracks.keep_stems` (engineer): the song's live stem levels and mutes saved into its `song.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StemsKeep {
    pub song_id: SongId,
}

/// `tracks.reset_stems` (engineer): back to the song's own levels and mutes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StemsReset {
    pub song_id: SongId,
}

/// `message.send` (CORE-API 11, 2026-11-27 wave 3): a message to one phone (`to`) or to every joined phone except
/// the sender's own (`to: null`). `text` is 1 to 80 characters after trimming.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSend {
    pub to: Option<MusicianId>,
    pub text: String,
}

/// `message.seen`: the phone has shown the message, so the socket that sent it hears about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSeen {
    pub message_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MixSetSend {
    pub musician_id: MusicianId,
    pub source: Source,
    pub db: Db,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MixSetMute {
    pub musician_id: MusicianId,
    pub source: Source,
    pub on: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MixSetPan {
    pub musician_id: MusicianId,
    pub source: Source,
    pub pos: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MixSetMaster {
    pub musician_id: MusicianId,
    pub db: Db,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MixSetMe {
    pub musician_id: MusicianId,
    pub sources: Vec<Source>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MixSetTone {
    pub musician_id: MusicianId,
    pub tone: Tone,
}

/// `strip.set_fx_send`: input `input`'s shared send into `fx`, null..+6 dB.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StripFxSend {
    pub input: u32,
    pub fx: FxKind,
    pub db: Db,
}

/// `strip.set`: one wl-dsp param of one module of an input strip (CORE-API section 7).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StripSet {
    pub input: u32,
    pub module_id: String,
    pub param: String,
    pub value: ParamValue,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StripActivity {
    pub input: u32,
    pub module_id: String,
    pub on: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FxSet {
    pub fx: FxKind,
    pub param: String,
    pub value: ParamValue,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoutingSet {
    pub patch: Patch,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingConfirm {
    pub token: String,
}

/// `safety.set`: absent `musician_id` = the default for new musicians; absent settings stay as they are.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SafetySet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub musician_id: Option<MusicianId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling_db: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safe_start_db: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_in_ms: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct HouseSetDelay {
    /// 0..100.
    pub ms: f32,
}

/// `solo.set`: the source as heard in that musician's mix (after-fader); `musician_id: null` = before any mix.
/// Changes the `solo` bus only, never a phone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoloSet {
    pub source: Source,
    pub musician_id: Option<MusicianId>,
    pub on: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageLock {
    pub on: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicianAdd {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicianRename {
    pub musician_id: MusicianId,
    pub name: String,
}

/// `musician.remove` and `musician.release`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicianRef {
    pub musician_id: MusicianId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicianSetRole {
    pub musician_id: MusicianId,
    pub role: Role,
}

/// `pins.set`: 6-digit PINs; an absent one stays as it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinsSet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_pin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engineer_pin: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSelect {
    pub device: Device,
}

/// `song.import`: a folder or ZIP on the PC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongImport {
    pub path: String,
}

/// `song.render_copy` (CORE-API 11, 2026-11-30 phase 6): a rendered copy of a saved song in another key or tempo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SongRenderCopy {
    pub song_id: SongId,
    /// -6..6; 0 with `tempo_pct` 100 is the same song (`out_of_range`).
    pub semitones: f32,
    /// 75..125; 100 with `semitones` 0 is the same song (`out_of_range`).
    pub tempo_pct: f32,
}

/// `song.render_cancel` (CORE-API 11, 2026-11-30 phase 6): no fields, one job runs at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongRenderCancel {}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SongSave {
    pub song: Song,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetlistSave {
    pub setlist: Setlist,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetlistDelete {
    pub setlist_id: SetlistId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibrarySetPath {
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibrarySetGroups {
    pub groups: Vec<StemGroup>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongGet {
    pub song_id: SongId,
}

/// `song.waveform` (CORE-API 11): a saved song's waveform.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongWaveform {
    pub song_id: SongId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetlistGet {
    pub setlist_id: SetlistId,
}

/// `settings.set`: an absent field stays as it is; `wifi_name: null` clears it; `band_password` replaces the band
/// password (1 to `limits::BAND_PASSWORD_MAX_CHARS` characters after trimming; it is never cleared).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SettingsSet {
    #[serde(default, with = "double_option", skip_serializing_if = "Option::is_none")]
    pub wifi_name: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_password: Option<String>,
    /// The address `join.url` and `join.http_url` use (a host name or an IPv4 address); `null` goes back to the best
    /// of `join.candidates`.
    #[serde(default, with = "double_option", skip_serializing_if = "Option::is_none")]
    pub join_host: Option<Option<String>>,
    /// The folders `song.import` and `library.browse` may read (absolute, existing); the library folder is always one too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_roots: Option<Vec<String>>,
    /// The show's player settings: the fade length, the spoken cues, or both (CORE-API 11, 2026-11-30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player: Option<PlayerSet>,
}

/// `library.browse`: the import roots when `path` is absent or null, else the folder at `path`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryBrowse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SongDelete {
    pub song_id: SongId,
}

/// `midi.learn` (CORE-API 11, 2026-11-30).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiLearn {
    pub on: bool,
}

/// `midi.set`: an absent field stays as it is; a port of `null` turns that side off.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MidiSet {
    #[serde(default, with = "double_option", skip_serializing_if = "Option::is_none")]
    pub in_port: Option<Option<String>>,
    #[serde(default, with = "double_option", skip_serializing_if = "Option::is_none")]
    pub out_port: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map: Option<MidiMap>,
}

/// A transport command (CORE-API 5.2 minus `tracks.set_group_level` and `tracks.set_group_mute`), as the transport
/// machine takes it.
#[derive(Clone, Debug, PartialEq)]
pub enum TransportCmd {
    Play(TransportPlay),
    Cue(TransportCue),
    Stop(TransportStop),
    Jump(TransportJump),
    Seek(TransportSeek),
    Loop(TransportLoop),
    Vamp(TransportVamp),
    Repeat(TransportRepeat),
    Cancel(TransportCancel),
    /// `transport.go_next`: a crossfade to the next item at the next bar line (CORE-API 11, 2026-11-30).
    GoNext(TransportGoNext),
    /// `transport.click`: the click on its own, stopped only (CORE-API 11, 2026-11-30 player phase 3).
    Click(TransportClick),
    /// `transport.unfade`: the tracks fading out come back to full (CORE-API 11, 2026-11-30).
    Unfade,
    Select(SetlistSelect),
    Next,
    Prev,
}

/// A stage-control command (CORE-API 5.2): from a leader, the engineer, or the MIDI map.
#[derive(Clone, Debug, PartialEq)]
pub enum LeaderCmd {
    Transport(TransportCmd),
    SetGroupLevel(GroupLevel),
    SetGroupMute(GroupMute),
    /// `pad.set` (CORE-API 11, 2026-11-30).
    SetPad(PadSet),
}

/// A change to one mix (CORE-API 5.1; the 5.3 `mix.*` messages name the musician).
#[derive(Clone, Debug, PartialEq)]
pub enum MixCmd {
    SetSend(SetSend),
    SetMute(SetMute),
    SetPan(SetPan),
    SetMaster(SetMaster),
    SetMe(SetMe),
    MoreMe(MoreMe),
    SetTone(SetTone),
    SetBuffer(SetBuffer),
    /// `reset_mix`: back to the musician's default mix.
    ResetMix,
    /// `mix.set_default`: the current mix becomes the default.
    SetDefault,
}

impl ClientMsg {
    /// The 5.2 command this message is, if it is one.
    pub fn leader_cmd(&self) -> Option<LeaderCmd> {
        let t = |c| Some(LeaderCmd::Transport(c));
        match self {
            ClientMsg::TransportPlay(p) => t(TransportCmd::Play(p.clone())),
            ClientMsg::TransportCue(p) => t(TransportCmd::Cue(p.clone())),
            ClientMsg::TransportStop(p) => t(TransportCmd::Stop(*p)),
            ClientMsg::TransportUnfade(_) => t(TransportCmd::Unfade),
            ClientMsg::TransportJump(p) => t(TransportCmd::Jump(p.clone())),
            ClientMsg::TransportSeek(p) => t(TransportCmd::Seek(*p)),
            ClientMsg::TransportLoop(p) => t(TransportCmd::Loop(p.clone())),
            ClientMsg::TransportVamp(p) => t(TransportCmd::Vamp(*p)),
            ClientMsg::TransportRepeat(p) => t(TransportCmd::Repeat(p.clone())),
            ClientMsg::TransportCancel(p) => t(TransportCmd::Cancel(*p)),
            ClientMsg::TransportGoNext(p) => t(TransportCmd::GoNext(*p)),
            ClientMsg::TransportClick(p) => t(TransportCmd::Click(*p)),
            ClientMsg::SetlistSelect(p) => t(TransportCmd::Select(p.clone())),
            ClientMsg::SetlistNext(_) => t(TransportCmd::Next),
            ClientMsg::SetlistPrev(_) => t(TransportCmd::Prev),
            ClientMsg::TracksSetGroupLevel(p) => Some(LeaderCmd::SetGroupLevel(p.clone())),
            ClientMsg::TracksSetGroupMute(p) => Some(LeaderCmd::SetGroupMute(p.clone())),
            ClientMsg::PadSet(p) => Some(LeaderCmd::SetPad(p.clone())),
            _ => None,
        }
    }

    /// The mix change this message is: `(None, cmd)` for the sender's own mix (5.1), `(Some(id), cmd)` for an
    /// engineer's `mix.*` (5.3).
    pub fn mix_cmd(&self) -> Option<(Option<&str>, MixCmd)> {
        Some(match self {
            ClientMsg::SetSend(p) => (None, MixCmd::SetSend(p.clone())),
            ClientMsg::SetMute(p) => (None, MixCmd::SetMute(p.clone())),
            ClientMsg::SetPan(p) => (None, MixCmd::SetPan(p.clone())),
            ClientMsg::SetMaster(p) => (None, MixCmd::SetMaster(*p)),
            ClientMsg::SetMe(p) => (None, MixCmd::SetMe(p.clone())),
            ClientMsg::MoreMe(p) => (None, MixCmd::MoreMe(*p)),
            ClientMsg::SetTone(p) => (None, MixCmd::SetTone(*p)),
            ClientMsg::SetBuffer(p) => (None, MixCmd::SetBuffer(*p)),
            ClientMsg::ResetMix(_) => (None, MixCmd::ResetMix),
            ClientMsg::MixSetSend(p) => {
                (Some(p.musician_id.as_str()), MixCmd::SetSend(SetSend { source: p.source.clone(), db: p.db }))
            }
            ClientMsg::MixSetMute(p) => {
                (Some(p.musician_id.as_str()), MixCmd::SetMute(SetMute { source: p.source.clone(), on: p.on }))
            }
            ClientMsg::MixSetPan(p) => {
                (Some(p.musician_id.as_str()), MixCmd::SetPan(SetPan { source: p.source.clone(), pos: p.pos }))
            }
            ClientMsg::MixSetMaster(p) => (Some(p.musician_id.as_str()), MixCmd::SetMaster(SetMaster { db: p.db })),
            ClientMsg::MixSetMe(p) => {
                (Some(p.musician_id.as_str()), MixCmd::SetMe(SetMe { sources: p.sources.clone() }))
            }
            ClientMsg::MixSetTone(p) => (Some(p.musician_id.as_str()), MixCmd::SetTone(SetTone { tone: p.tone })),
            ClientMsg::MixSetDefault(p) => (Some(p.musician_id.as_str()), MixCmd::SetDefault),
            _ => return None,
        })
    }
}
