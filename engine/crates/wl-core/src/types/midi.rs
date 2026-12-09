//! The MIDI map document (MIDI.md section 2-3). Rules and mapping: `crate::midi`.
use super::msg_client::{
    Empty, GroupLevel, GroupMute, JumpAt, PadSet, SetlistSelect, TransportCancel, TransportCue, TransportJump, TransportLoop,
    TransportPlay, TransportRepeat, TransportStop, TransportVamp,
};
use super::song::SectionKind;
use serde::{Deserialize, Serialize};

/// `midi-map.json`, schema 1: the input bindings and the cue output settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MidiMap {
    pub schema: u32,
    #[serde(rename = "in")]
    pub bindings: Vec<MidiBinding>,
    pub out: MidiOutMap,
}

/// One input binding: `{"match": {...}, "action": "<name>", "args": {...}}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MidiBinding {
    #[serde(rename = "match")]
    pub matcher: MidiMatch,
    #[serde(flatten)]
    pub action: MidiAction,
}

/// What a binding listens for. `number` and `min_value` are absent for `pc`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiMatch {
    #[serde(rename = "type")]
    pub kind: MidiMsgType,
    /// 1..16.
    pub channel: u8,
    /// Note or CC number, 0..127.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u8>,
    /// Lowest note velocity or CC value that fires, 0..127.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_value: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MidiMsgType {
    NoteOn,
    Cc,
    Pc,
}

/// A binding's action and its `args`: a CORE-API 5.2 type, or one of the map actions of MIDI.md section 2.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", content = "args")]
pub enum MidiAction {
    #[serde(rename = "transport.play")]
    TransportPlay(TransportPlay),
    #[serde(rename = "transport.cue")]
    TransportCue(TransportCue),
    #[serde(rename = "transport.stop")]
    TransportStop(TransportStop),
    #[serde(rename = "transport.jump")]
    TransportJump(TransportJump),
    #[serde(rename = "transport.loop")]
    TransportLoop(TransportLoop),
    #[serde(rename = "transport.vamp")]
    TransportVamp(TransportVamp),
    #[serde(rename = "transport.repeat")]
    TransportRepeat(TransportRepeat),
    #[serde(rename = "transport.cancel")]
    TransportCancel(TransportCancel),
    /// The tracks fading out come back to full (CORE-API 11, 2026-11-30).
    #[serde(rename = "transport.unfade")]
    TransportUnfade(Empty),
    #[serde(rename = "setlist.select")]
    SetlistSelect(SetlistSelect),
    #[serde(rename = "setlist.next")]
    SetlistNext(Empty),
    #[serde(rename = "setlist.prev")]
    SetlistPrev(Empty),
    #[serde(rename = "tracks.set_group_level")]
    TracksSetGroupLevel(GroupLevel),
    /// The group's house mute, the level kept (CORE-API 11, 2026-11-30).
    #[serde(rename = "tracks.set_group_mute")]
    TracksSetGroupMute(GroupMute),
    /// The pad's sound, key, level and fade (CORE-API 11, 2026-11-30).
    #[serde(rename = "pad.set")]
    PadSet(PadSet),
    /// `transport.play` when stopped, else `transport.stop` with `args.when`.
    #[serde(rename = "transport.play_or_stop")]
    PlayOrStop(TransportStop),
    /// `transport.loop` on the current section: on if off, off if on.
    #[serde(rename = "transport.loop_current")]
    LoopCurrent(Empty),
    /// `transport.vamp` on if off; if on, off (exit at the section end).
    #[serde(rename = "transport.vamp_switch")]
    VampSwitch(Empty),
    /// `transport.jump` to the next section of `args.kind`, `at: args.at`.
    #[serde(rename = "transport.jump_next_kind")]
    JumpNextKind(JumpNextKind),
    /// `setlist.select` index = the Program Change number; with no setlist loaded: nothing, and an `alert`.
    #[serde(rename = "setlist.select_by_program")]
    SelectByProgram(Empty),
}

/// `args` of `transport.jump_next_kind`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JumpNextKind {
    pub kind: SectionKind,
    pub at: JumpAt,
}

/// The cue output settings (MIDI.md section 3). Default: channel 15, song_program true, 102, 103, 104.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiOutMap {
    /// 1..16.
    pub channel: u8,
    pub song_program: bool,
    pub section_cc: u8,
    pub kind_cc: u8,
    pub stop_cc: u8,
}
