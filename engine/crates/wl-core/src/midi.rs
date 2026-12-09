//! MIDI control in and cues out (MIDI.md). Raw bytes in, raw bytes out; ports and threads live in wl-server.

use crate::types::{
    Empty, JumpAt, JumpNextKind, LeaderCmd, MidiAction, MidiBinding, MidiMap, MidiMatch, MidiMsgType,
    MidiOutMap, SectionKind, SetlistSelect, Song, StopWhen, TransportCmd, TransportInfo, TransportJump,
    TransportLoop, TransportPlay, TransportState, TransportStop, TransportVamp,
};
use arrayvec::ArrayVec;

/// A MIDI input message the map can match. Channels are 1..16.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiIn {
    /// Velocity above 0 (a note on with velocity 0 is a note off and is ignored).
    NoteOn { channel: u8, note: u8, velocity: u8 },
    Cc { channel: u8, number: u8, value: u8 },
    Pc { channel: u8, program: u8 },
}

impl MidiIn {
    /// Parses one raw MIDI message (status byte first); None for anything the map cannot match.
    pub fn parse(bytes: &[u8]) -> Option<MidiIn> {
        let (&status, data) = bytes.split_first()?;
        if status < 0x80 || status >= 0xF0 {
            return None;
        }
        let channel = (status & 0x0F) + 1;
        let byte = |i: usize| data.get(i).copied().filter(|b| *b < 0x80);
        match status & 0xF0 {
            0x90 => {
                let (note, velocity) = (byte(0)?, byte(1)?);
                (velocity > 0).then_some(MidiIn::NoteOn { channel, note, velocity })
            }
            0xB0 => Some(MidiIn::Cc { channel, number: byte(0)?, value: byte(1)? }),
            0xC0 => Some(MidiIn::Pc { channel, program: byte(0)? }),
            _ => None,
        }
    }

    /// The map's type name: `note_on`, `cc` or `pc`.
    pub fn kind(&self) -> MidiMsgType {
        match self {
            MidiIn::NoteOn { .. } => MidiMsgType::NoteOn,
            MidiIn::Cc { .. } => MidiMsgType::Cc,
            MidiIn::Pc { .. } => MidiMsgType::Pc,
        }
    }

    /// The channel, 1..16.
    pub fn channel(&self) -> u8 {
        match *self {
            MidiIn::NoteOn { channel, .. } | MidiIn::Cc { channel, .. } | MidiIn::Pc { channel, .. } => channel,
        }
    }

    /// (number, value): note and velocity, CC number and value; a Program Change has its program as the value.
    pub fn number_value(&self) -> (Option<u8>, u8) {
        match *self {
            MidiIn::NoteOn { note, velocity, .. } => (Some(note), velocity),
            MidiIn::Cc { number, value, .. } => (Some(number), value),
            MidiIn::Pc { program, .. } => (None, program),
        }
    }
}

/// What the map needs to resolve the map actions of MIDI.md section 2.
#[derive(Clone, Copy, Debug)]
pub struct MapCtx<'a> {
    pub transport: &'a TransportInfo,
    /// The song the transport is on, if any (for `loop_current` and `jump_next_kind`).
    pub song: Option<&'a Song>,
}

/// The result of an input that matched a binding.
#[derive(Clone, Debug, PartialEq)]
pub enum Mapped {
    /// Run as a leader command (MIDI input has leader rights and obeys the stage lock).
    Command(LeaderCmd),
    /// Nothing to run; send this `alert` text to the desk (`select_by_program` with no setlist loaded).
    Alert(String),
}

/// True when `m` fits `msg`: type and channel, then for notes and CCs the number (absent = any: our reading) and
/// value >= min_value; a Program Change matches on type and channel only.
fn fits(m: &MidiMatch, msg: &MidiIn) -> bool {
    if m.kind != msg.kind() || m.channel != msg.channel() {
        return false;
    }
    let (number, value) = msg.number_value();
    match msg {
        MidiIn::Pc { .. } => true,
        _ => m.number.is_none_or(|n| Some(n) == number) && value >= m.min_value.unwrap_or(0),
    }
}

/// Maps one input through the first binding whose `match` fits (type, channel, number, value >= min_value), resolving
/// map actions against `ctx`: `play_or_stop` plays when stopped, else stops with `args.when`; `loop_current` toggles
/// the loop on the current section; `vamp_switch` toggles vamp; `jump_next_kind` jumps to the next section of that
/// kind; `select_by_program` selects index = program in the loaded setlist. None when nothing matches or the action
/// cannot apply (no current section, no next section of that kind).
pub fn map_input(map: &MidiMap, msg: &MidiIn, ctx: &MapCtx<'_>) -> Option<Mapped> {
    let binding = map.bindings.iter().find(|b| fits(&b.matcher, msg))?;
    let t = |cmd: TransportCmd| Some(Mapped::Command(LeaderCmd::Transport(cmd)));
    let info = ctx.transport;
    match &binding.action {
        MidiAction::TransportPlay(p) => t(TransportCmd::Play(p.clone())),
        MidiAction::TransportCue(p) => t(TransportCmd::Cue(p.clone())),
        MidiAction::TransportStop(p) => t(TransportCmd::Stop(*p)),
        MidiAction::TransportJump(p) => t(TransportCmd::Jump(p.clone())),
        MidiAction::TransportLoop(p) => t(TransportCmd::Loop(p.clone())),
        MidiAction::TransportVamp(p) => t(TransportCmd::Vamp(*p)),
        MidiAction::TransportRepeat(p) => t(TransportCmd::Repeat(p.clone())),
        MidiAction::TransportCancel(p) => t(TransportCmd::Cancel(*p)),
        MidiAction::TransportUnfade(_) => t(TransportCmd::Unfade),
        MidiAction::SetlistSelect(p) => t(TransportCmd::Select(p.clone())),
        MidiAction::SetlistNext(_) => t(TransportCmd::Next),
        MidiAction::SetlistPrev(_) => t(TransportCmd::Prev),
        MidiAction::TracksSetGroupLevel(p) => Some(Mapped::Command(LeaderCmd::SetGroupLevel(p.clone()))),
        MidiAction::TracksSetGroupMute(p) => Some(Mapped::Command(LeaderCmd::SetGroupMute(p.clone()))),
        MidiAction::PadSet(p) => Some(Mapped::Command(LeaderCmd::SetPad(p.clone()))),
        MidiAction::PlayOrStop(stop) => {
            if info.state == TransportState::Stopped {
                t(TransportCmd::Play(TransportPlay::default()))
            } else {
                t(TransportCmd::Stop(*stop))
            }
        }
        MidiAction::LoopCurrent(_) => {
            let section_id = info.section_id.clone()?;
            let on = info.state != TransportState::Looping;
            t(TransportCmd::Loop(TransportLoop { section_id, on }))
        }
        MidiAction::VampSwitch(_) => {
            let on = info.state != TransportState::Vamping;
            t(TransportCmd::Vamp(TransportVamp { on }))
        }
        MidiAction::JumpNextKind(JumpNextKind { kind, at }) => {
            let song = ctx.song?;
            let next = song.sections.iter().find(|s| s.kind == *kind && s.start_sample > info.position)?;
            t(TransportCmd::Jump(TransportJump { section_id: Some(next.id.clone()), block_id: None, at: *at }))
        }
        MidiAction::SelectByProgram(_) => match &info.setlist_id {
            Some(setlist_id) => {
                let index = msg.number_value().1 as u32;
                let select = SetlistSelect { setlist_id: setlist_id.clone(), index: Some(index), item_id: None };
                t(TransportCmd::Select(select))
            }
            None => Some(Mapped::Alert("MIDI Program Change: no setlist is loaded, so there is nothing to select.".into())),
        },
    }
}

fn note(channel: u8, number: u8) -> MidiMatch {
    MidiMatch { kind: MidiMsgType::NoteOn, channel, number: Some(number), min_value: Some(1) }
}

/// The default map (MIDI.md 2): channel 16, note 60 play_or_stop (when bar), 62 setlist.next, 64 loop_current,
/// 65 vamp_switch, 67 jump_next_kind (chorus, bar), Program Change select_by_program; out channel 15,
/// song_program true, CCs 102, 103, 104. Equal to fixture midi-map-valid.json.
pub fn default_map() -> MidiMap {
    let bind = |matcher: MidiMatch, action: MidiAction| MidiBinding { matcher, action };
    MidiMap {
        schema: 1,
        bindings: vec![
            bind(note(16, 60), MidiAction::PlayOrStop(TransportStop { when: StopWhen::Bar, fade_ms: None })),
            bind(note(16, 62), MidiAction::SetlistNext(Empty {})),
            bind(note(16, 64), MidiAction::LoopCurrent(Empty {})),
            bind(note(16, 65), MidiAction::VampSwitch(Empty {})),
            bind(note(16, 67), MidiAction::JumpNextKind(JumpNextKind { kind: SectionKind::Chorus, at: JumpAt::Bar })),
            bind(
                MidiMatch { kind: MidiMsgType::Pc, channel: 16, number: None, min_value: None },
                MidiAction::SelectByProgram(Empty {}),
            ),
        ],
        out: MidiOutMap { channel: 15, song_program: true, section_cc: 102, kind_cc: 103, stop_cc: 104 },
    }
}

/// A transport moment that sends MIDI out (MIDI.md section 3), resolved by the engine from its transport events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    /// `program` = `song.midi.program`; `setlist_index` = the item's index when playing from a setlist.
    SongStart { program: Option<u8>, setlist_index: Option<u32> },
    /// `index` = the section's index in the song (0-based).
    SectionStart { index: u32, kind: SectionKind },
    Stop,
}

/// One raw MIDI message to send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MidiOutMsg {
    pub bytes: [u8; 3],
    pub len: u8,
}

impl MidiOutMsg {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

/// The messages a cue sends on `out.channel` (MIDI.md 3): song start = Program Change of the program, or of the
/// setlist index when the program is null, none with neither (or when `song_program` is false); section start = CC
/// `section_cc` = index, then CC `kind_cc` = kind code; stop = CC `stop_cc` value 0. A value above 127 (a program,
/// setlist index or section index) is not sent as a wrong number: a song start sends nothing, a section index is
/// held at 127 (our reading).
pub fn cue_messages(out: &MidiOutMap, cue: &Cue) -> ArrayVec<MidiOutMsg, 2> {
    let ch = out.channel.clamp(1, 16) - 1;
    let pc = |program: u8| MidiOutMsg { bytes: [0xC0 | ch, program & 0x7F, 0], len: 2 };
    let cc = |number: u8, value: u8| MidiOutMsg { bytes: [0xB0 | ch, number & 0x7F, value & 0x7F], len: 3 };
    let mut msgs = ArrayVec::new();
    match *cue {
        Cue::SongStart { program, setlist_index } => {
            if out.song_program {
                let program = match program {
                    Some(p) => (p <= 127).then_some(p),
                    None => setlist_index.filter(|i| *i <= 127).map(|i| i as u8),
                };
                if let Some(p) = program {
                    msgs.push(pc(p));
                }
            }
        }
        Cue::SectionStart { index, kind } => {
            msgs.push(cc(out.section_cc, index.min(127) as u8));
            msgs.push(cc(out.kind_cc, kind.midi_code()));
        }
        Cue::Stop => msgs.push(cc(out.stop_cc, 0)),
    }
    msgs
}
