//! MIDI.md: the input map (incl. the map-only actions) and the cue output.
mod common;

use common::*;
use wl_core::midi::*;
use wl_core::types::*;

fn info(state: TransportState, section: Option<&str>, position: u64, setlist: Option<&str>) -> TransportInfo {
    TransportInfo {
        state,
        song_id: Some("gentle-hill".into()),
        setlist_id: setlist.map(str::to_string),
        position,
        section_id: section.map(str::to_string),
        ..TransportInfo::default()
    }
}

fn map_note(note: u8, t: &TransportInfo, song: Option<&Song>) -> Option<Mapped> {
    let msg = MidiIn::parse(&[0x9F, note, 100]).unwrap(); // channel 16
    map_input(&default_map(), &msg, &MapCtx { transport: t, song })
}

fn transport(cmd: TransportCmd) -> Option<Mapped> {
    Some(Mapped::Command(LeaderCmd::Transport(cmd)))
}

#[test]
fn the_default_map_is_the_fixture() {
    assert_eq!(default_map(), doc::<MidiMap>("midi-map-valid.json"));
}

#[test]
fn raw_bytes_parse_to_notes_ccs_and_program_changes_only() {
    assert_eq!(MidiIn::parse(&[0x9F, 60, 100]), Some(MidiIn::NoteOn { channel: 16, note: 60, velocity: 100 }));
    assert_eq!(MidiIn::parse(&[0x90, 60, 0]), None, "velocity 0 is a note off");
    assert_eq!(MidiIn::parse(&[0x80, 60, 64]), None, "note off");
    assert_eq!(MidiIn::parse(&[0xB2, 7, 127]), Some(MidiIn::Cc { channel: 3, number: 7, value: 127 }));
    assert_eq!(MidiIn::parse(&[0xCF, 5]), Some(MidiIn::Pc { channel: 16, program: 5 }));
    for bad in [&[][..], &[0x9F, 60], &[0x3C, 100], &[0x9F, 0x80, 1], &[0xF8], &[0xCF]] {
        assert_eq!(MidiIn::parse(bad), None, "{bad:?}");
    }
}

/// A map with one binding (MIDI.md 2): channel 16, note 66, this action with empty args.
fn one_note_map(action: &str) -> MidiMap {
    let map = serde_json::json!({
        "schema": 1,
        "in": [{"match": {"type": "note_on", "channel": 16, "number": 66, "min_value": 1},
                "action": action, "args": {}}],
        "out": {"channel": 15, "song_program": true, "section_cc": 102, "kind_cc": 103, "stop_cc": 104},
    });
    serde_json::from_value(map).unwrap_or_else(|e| panic!("{action}: {e}"))
}

#[test]
fn the_map_takes_transport_unfade_as_an_action() {
    let playing = info(TransportState::Playing, Some("verse-1"), 700_000, None);
    let msg = MidiIn::parse(&[0x9F, 66, 100]).unwrap(); // channel 16, note 66
    let mapped = map_input(&one_note_map("transport.unfade"), &msg, &MapCtx { transport: &playing, song: None });
    assert_eq!(mapped, transport(TransportCmd::Unfade), "a pedal brings the tracks back (CORE-API 11, 2026-11-30)");
}

#[test]
fn play_or_stop_plays_when_stopped_and_stops_at_the_bar_otherwise() {
    let stopped = info(TransportState::Stopped, None, 0, None);
    assert_eq!(map_note(60, &stopped, None), transport(TransportCmd::Play(TransportPlay { from_section: None })));
    for state in [TransportState::Playing, TransportState::CountIn, TransportState::Looping, TransportState::Vamping] {
        let playing = info(state, Some("verse-1"), 700_000, None);
        let bar_stop = TransportCmd::Stop(TransportStop { when: StopWhen::Bar, fade_ms: None });
        assert_eq!(map_note(60, &playing, None), transport(bar_stop));
    }
    assert_eq!(map_note(62, &stopped, None), transport(TransportCmd::Next));
}

#[test]
fn loop_current_and_vamp_switch_toggle_on_the_current_section() {
    let playing = info(TransportState::Playing, Some("verse-1"), 700_000, None);
    let looping = info(TransportState::Looping, Some("verse-1"), 700_000, None);
    let on = |on| transport(TransportCmd::Loop(TransportLoop { section_id: "verse-1".into(), on }));
    assert_eq!(map_note(64, &playing, None), on(true));
    assert_eq!(map_note(64, &looping, None), on(false));
    assert_eq!(map_note(64, &info(TransportState::Playing, None, 0, None), None), None, "no current section");
    let vamping = info(TransportState::Vamping, Some("verse-1"), 700_000, None);
    assert_eq!(map_note(65, &playing, None), transport(TransportCmd::Vamp(TransportVamp { on: true })));
    assert_eq!(map_note(65, &vamping, None), transport(TransportCmd::Vamp(TransportVamp { on: false })));
}

#[test]
fn jump_next_kind_jumps_to_the_next_section_of_that_kind() {
    let song: Song = doc("song-valid.json");
    let jump = |id: &str| {
        transport(TransportCmd::Jump(TransportJump { section_id: Some(id.into()), block_id: None, at: JumpAt::Bar }))
    };
    let in_verse_1 = info(TransportState::Playing, Some("verse-1"), 700_000, None);
    assert_eq!(map_note(67, &in_verse_1, Some(&song)), jump("chorus-1"));
    let in_chorus_1 = info(TransportState::Playing, Some("chorus-1"), 2_000_000, None);
    assert_eq!(map_note(67, &in_chorus_1, Some(&song)), jump("chorus-2"));
    let in_bridge = info(TransportState::Playing, Some("bridge"), 6_000_000, None);
    assert_eq!(map_note(67, &in_bridge, Some(&song)), None, "no chorus left");
    assert_eq!(map_note(67, &in_verse_1, None), None, "no song");
}

#[test]
fn select_by_program_selects_that_index_or_alerts_with_no_setlist() {
    let pc = MidiIn::parse(&[0xCF, 3]).unwrap();
    let loaded = info(TransportState::Playing, Some("verse-1"), 700_000, Some("2026-11-29"));
    let ctx = MapCtx { transport: &loaded, song: None };
    assert_eq!(
        map_input(&default_map(), &pc, &ctx),
        transport(TransportCmd::Select(SetlistSelect {
            setlist_id: "2026-11-29".into(),
            index: Some(3),
            item_id: None
        }))
    );
    let none = info(TransportState::Stopped, None, 0, None);
    assert!(matches!(map_input(&default_map(), &pc, &MapCtx { transport: &none, song: None }), Some(Mapped::Alert(_))));
}

#[test]
fn only_a_matching_type_channel_number_and_minimum_value_fires() {
    let stopped = info(TransportState::Stopped, None, 0, None);
    let ctx = MapCtx { transport: &stopped, song: None };
    let map = default_map();
    let fire = |bytes: &[u8]| map_input(&map, &MidiIn::parse(bytes).unwrap(), &ctx);
    assert_eq!(fire(&[0x9E, 60, 100]), None, "channel 15");
    assert_eq!(fire(&[0x9F, 61, 100]), None, "unmapped note");
    assert_eq!(fire(&[0xBF, 60, 100]), None, "a CC is not a note");
    let mut strict = default_map();
    strict.bindings[0].matcher.min_value = Some(64);
    let soft = MidiIn::parse(&[0x9F, 60, 63]).unwrap();
    assert_eq!(map_input(&strict, &soft, &ctx), None, "below min_value");
    let hard = MidiIn::parse(&[0x9F, 60, 64]).unwrap();
    assert!(map_input(&strict, &hard, &ctx).is_some());
    // Plain CORE-API 5.2 actions map straight through.
    let mut plain = default_map();
    plain.bindings[0].action = MidiAction::SetlistPrev(Empty {});
    plain.bindings[1].action =
        MidiAction::TracksSetGroupLevel(GroupLevel { group: "drums".into(), db: Some(-3.0) });
    assert_eq!(map_input(&plain, &MidiIn::parse(&[0x9F, 60, 1]).unwrap(), &ctx), transport(TransportCmd::Prev));
    assert_eq!(
        map_input(&plain, &MidiIn::parse(&[0x9F, 62, 1]).unwrap(), &ctx),
        Some(Mapped::Command(LeaderCmd::SetGroupLevel(GroupLevel { group: "drums".into(), db: Some(-3.0) })))
    );
    // The queue's own commands are CORE-API 5.2 types too (CORE-API 11, 2026-11-30).
    plain.bindings[0].action =
        MidiAction::TransportRepeat(TransportRepeat { mode: RepeatMode::Once, section_id: None });
    plain.bindings[1].action = MidiAction::TransportCancel(TransportCancel { queue_id: 4 });
    assert_eq!(
        map_input(&plain, &MidiIn::parse(&[0x9F, 60, 1]).unwrap(), &ctx),
        transport(TransportCmd::Repeat(TransportRepeat { mode: RepeatMode::Once, section_id: None }))
    );
    assert_eq!(
        map_input(&plain, &MidiIn::parse(&[0x9F, 62, 1]).unwrap(), &ctx),
        transport(TransportCmd::Cancel(TransportCancel { queue_id: 4 }))
    );
    // The group's house mute maps the same way (CORE-API 11, 2026-11-30).
    plain.bindings[1].action = MidiAction::TracksSetGroupMute(GroupMute { group: "drums".into(), on: true });
    assert_eq!(
        map_input(&plain, &MidiIn::parse(&[0x9F, 62, 1]).unwrap(), &ctx),
        Some(Mapped::Command(LeaderCmd::SetGroupMute(GroupMute { group: "drums".into(), on: true })))
    );
}

fn bytes(msgs: &[MidiOutMsg]) -> Vec<Vec<u8>> {
    msgs.iter().map(|m| m.as_bytes().to_vec()).collect()
}

#[test]
fn cues_send_program_change_section_and_kind_ccs_and_the_stop_cc() {
    let out = default_map().out; // channel 15: status 0xCE / 0xBE
    let song_start = |program, setlist_index| bytes(&cue_messages(&out, &Cue::SongStart { program, setlist_index }));
    assert_eq!(song_start(Some(5), Some(1)), vec![vec![0xCE, 5]], "the song's program wins");
    assert_eq!(song_start(None, Some(1)), vec![vec![0xCE, 1]], "else the setlist index");
    assert!(song_start(None, None).is_empty(), "neither: no Program Change");
    assert!(song_start(None, Some(200)).is_empty(), "an index above 127 is not sent as a wrong program");
    let off = MidiOutMap { song_program: false, ..out.clone() };
    assert!(cue_messages(&off, &Cue::SongStart { program: Some(5), setlist_index: None }).is_empty());
    let section = cue_messages(&out, &Cue::SectionStart { index: 2, kind: SectionKind::Chorus });
    assert_eq!(bytes(&section), vec![vec![0xBE, 102, 2], vec![0xBE, 103, 3]]);
    let vamp = cue_messages(&out, &Cue::SectionStart { index: 9, kind: SectionKind::Custom });
    assert_eq!(bytes(&vamp)[1], vec![0xBE, 103, 9]);
    assert_eq!(bytes(&cue_messages(&out, &Cue::Stop)), vec![vec![0xBE, 104, 0]]);
}
