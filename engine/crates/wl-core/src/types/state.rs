//! Musicians, roles and the saved state (CORE-API sections 1-2).
use super::ids::*;
use super::limits::{CUE_DB_DEFAULT, FADE_OUT_DEFAULT_MS};
use super::midi::MidiMap;
use super::mix::{FxSends, FxState, Mix, SafetyBook};
use super::patch::Patch;
use super::serde_util::int_key_map;
use super::ChainSpec;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A role (CORE-API section 2). A musician entry is `musician` or `leader`; a session may also be `engineer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Musician,
    Leader,
    Engineer,
}

/// A musician entry: `{id, name, role}` (the `musician` field of `state`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Musician {
    pub id: MusicianId,
    pub name: String,
    pub role: Role,
}

/// A musician as lists show it: `{id, name, role, joined}` (`welcome`, engineer `state`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicianInfo {
    pub id: MusicianId,
    pub name: String,
    pub role: Role,
    pub joined: bool,
}

/// PIN hashes; `None` = not set, so that role cannot be gained remotely.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pins {
    pub leader: Option<String>,
    pub engineer: Option<String>,
}

/// A live token (128 random bits, made by the server): restores the musician and the role after a reconnect.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenRecord {
    pub token: String,
    pub role: Role,
    pub musician_id: Option<MusicianId>,
}

/// The MIDI ports and the map (MIDI.md); a port of `None` = MIDI off on that side.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MidiSettings {
    pub in_port: Option<String>,
    pub out_port: Option<String>,
    pub map: MidiMap,
}

/// The engineer's `state.midi`: the saved settings plus `learning` (CORE-API 11, 2026-11-30), which is never saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MidiState {
    #[serde(flatten)]
    pub settings: MidiSettings,
    pub learning: bool,
}

/// The MIDI ports this PC offers, by name (`midi_ports` in the engineer's state, CORE-API 11).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiPorts {
    #[serde(rename = "in")]
    pub inputs: Vec<String>,
    #[serde(rename = "out")]
    pub outputs: Vec<String>,
}

/// `<data>/state.json`, written atomically on every change (CORE-API section 1). After a restart everything comes
/// back as saved; if `ears_faded` was on it stays on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedState {
    /// 1.
    pub schema: u32,
    pub musicians: Vec<Musician>,
    /// Every mix, "Me" sources included.
    pub mixes: BTreeMap<MusicianId, Mix>,
    /// Each musician's default mix ("Engineer's mix", CORE-API 11): `reset_mix` restores it, `mix.set_default`
    /// saves it; a new musician's default is the mix it was created with. Absent in an older state.json = none.
    #[serde(default)]
    pub default_mixes: BTreeMap<MusicianId, Mix>,
    pub safety: SafetyBook,
    pub ears_faded: bool,
    pub pins: Pins,
    pub tokens: Vec<TokenRecord>,
    pub stage_locked: bool,
    /// `None` until a device is chosen (a patch always names its device).
    pub patch: Option<Patch>,
    /// Every input strip, by input number.
    #[serde(with = "int_key_map")]
    pub strips: BTreeMap<u32, ChainSpec>,
    pub fx: FxState,
    /// Each input's shared sends into the effects (`strip.set_fx_send`, CORE-API 11), by input number. Absent in an
    /// older state.json = none.
    #[serde(default, with = "int_key_map")]
    pub fx_sends: BTreeMap<u32, FxSends>,
    /// House level per stem group, null..+6 dB.
    pub group_levels: BTreeMap<GroupId, Db>,
    /// House mute per stem group (`tracks.set_group_mute`, CORE-API 11, 2026-11-30). Absent in an older state.json =
    /// every group heard: filled for every library group at start.
    #[serde(default)]
    pub group_mutes: BTreeMap<GroupId, bool>,
    pub midi: MidiSettings,
    /// `None` = `<data>/library`.
    pub library_path: Option<String>,
    /// The band WiFi name for the desk's join card (`settings.set`, CORE-API 11). Absent in an older state.json = none.
    #[serde(default)]
    pub wifi_name: Option<String>,
    /// The band password phones give on `join` (CORE-API 11), in clear: it is read out to the band. `None` in a fresh
    /// or an older state.json: the server generates one at start.
    #[serde(default)]
    pub band_password: Option<String>,
    /// The selected setlist and its item (CORE-API 11, E2E fix wave): restored at start. Absent in an older
    /// state.json = none.
    #[serde(default)]
    pub setlist_id: Option<SetlistId>,
    #[serde(default)]
    pub setlist_index: Option<u32>,
    /// The address phones are sent to (`settings.set {join_host}`); `None` = the best of `join.candidates`.
    #[serde(default)]
    pub join_host: Option<String>,
    /// `settings.set {import_roots}`; `None` = the default (the user's Music folder, if there is one).
    #[serde(default)]
    pub import_roots: Option<Vec<String>>,
    /// The show's player settings (CORE-API 11, 2026-11-30); absent in an older state.json = the defaults.
    #[serde(default)]
    pub player: Player,
    /// The pad's settings (CORE-API 11, 2026-11-30): its sound, key, level and fade, never whether it is on. Absent in
    /// an older state.json = no sound, follow, -12 dB, 5000 ms.
    #[serde(default)]
    pub pad: PadSettings,
}

impl SavedState {
    pub const SCHEMA: u32 = 1;

    /// The state of a first start: no musicians, safety defaults (CORE-API 8), ears not faded, no PINs, no patch,
    /// no strips, fx at their first flavors, no MIDI ports and the default map (MIDI.md 2). Filled by B1.
    pub fn fresh() -> Self {
        use super::mix::{DelayFlavor, FxUnit, ReverbFlavor, Safety};
        SavedState {
            schema: Self::SCHEMA,
            musicians: Vec::new(),
            mixes: BTreeMap::new(),
            default_mixes: BTreeMap::new(),
            safety: SafetyBook { default: Safety::DEFAULT, musicians: BTreeMap::new() },
            ears_faded: false,
            pins: Pins::default(),
            tokens: Vec::new(),
            stage_locked: false,
            patch: None,
            strips: BTreeMap::new(),
            fx: FxState {
                reverb: FxUnit { flavor: ReverbFlavor::Room, params: Default::default() },
                delay: FxUnit { flavor: DelayFlavor::Clean, params: Default::default() },
            },
            fx_sends: BTreeMap::new(),
            group_levels: BTreeMap::new(),
            group_mutes: BTreeMap::new(),
            midi: MidiSettings { in_port: None, out_port: None, map: crate::midi::default_map() },
            library_path: None,
            wifi_name: None,
            band_password: None,
            setlist_id: None,
            setlist_index: None,
            join_host: None,
            import_roots: None,
            player: Player::default(),
            pad: PadSettings::default(),
        }
    }
}

/// The show's player settings (CORE-API 11, 2026-11-30): what `transport.stop {when: "fade"}` takes when it names no
/// length of its own, and the spoken cues. Saved in state.json; the leader's and the engineer's `state` carry it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Player {
    /// 500..15000 ms.
    pub fade_ms: u32,
    /// The spoken cues (CORE-API 11, 2026-11-30 player phase 5); absent in an older state.json = off.
    #[serde(default)]
    pub cues: CueSettings,
}

impl Default for Player {
    fn default() -> Self {
        Player { fade_ms: FADE_OUT_DEFAULT_MS, cues: CueSettings::default() }
    }
}

/// The spoken cues' saved settings (CORE-API 11, 2026-11-30 player phase 5): whether the last bar before a landing
/// says its section's word and the count, which pack of `<library>/cues/` it speaks with, and its level.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CueSettings {
    /// Off by default.
    pub on: bool,
    /// The pack's folder name under `<library>/cues/`; None = none chosen.
    pub pack: Option<String>,
    /// The words' level, null..0 dB (null = silence); -6 dB when a show never set one.
    pub db: Db,
}

impl Default for CueSettings {
    fn default() -> Self {
        CueSettings { on: false, pack: None, db: Some(CUE_DB_DEFAULT) }
    }
}

/// `settings.set {player}`: the show's player settings to change; a field the message leaves out stays as it is
/// (CORE-API 11, 2026-11-30). The desk sets the cues without naming the fade length, and the other way round.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlayerSet {
    /// 500..15000 ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_ms: Option<u32>,
    /// The spoken cues (CORE-API 11, 2026-11-30 player phase 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cues: Option<CueSettings>,
}

/// The pad's saved settings (CORE-API 11, 2026-11-30): what `pad.set` sets, except `on`, which never saves (a restart
/// starts silent).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PadSettings {
    /// The sound's folder under `<library>/pads/`; None = none chosen.
    pub pad_id: Option<String>,
    /// A key name or `"follow"`.
    pub key: String,
    pub db: Db,
    pub fade_ms: u32,
}

impl Default for PadSettings {
    fn default() -> Self {
        use super::limits::{PAD_DB_DEFAULT, PAD_FADE_DEFAULT_MS};
        PadSettings { pad_id: None, key: crate::pad::FOLLOW.to_string(), db: Some(PAD_DB_DEFAULT), fade_ms: PAD_FADE_DEFAULT_MS }
    }
}
