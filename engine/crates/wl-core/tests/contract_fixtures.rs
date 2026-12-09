//! The contract fixtures (docs/contracts/fixtures) and the CORE-API section 9 examples against the wl-core types.
//! Documents that break a rule must still parse: rules are checked by the logic modules, not by serde.
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::path::PathBuf;
use wl_core::packet::{self, PacketError};
use wl_core::types::*;

fn contracts() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../docs/contracts")
}

fn fixture(name: &str) -> String {
    let path = contracts().join("fixtures").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// JSON equality where numbers compare by value (0 == 0.0) and a null field equals an absent one.
fn same_json(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            (x - y).abs() <= 1e-6 * x.abs().max(1.0)
        }
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same_json(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            let keys: std::collections::BTreeSet<&String> = x.keys().chain(y.keys()).collect();
            keys.into_iter().all(|k| same_json(x.get(k).unwrap_or(&Value::Null), y.get(k).unwrap_or(&Value::Null)))
        }
        _ => a == b,
    }
}

/// Parses `text` as T and checks that writing T back gives the same document (no field lost or renamed).
fn parse_round_trip<T: DeserializeOwned + Serialize>(what: &str, text: &str) -> T {
    let original: Value = serde_json::from_str(text).unwrap_or_else(|e| panic!("{what}: not JSON: {e}"));
    let typed: T = serde_json::from_str(text).unwrap_or_else(|e| panic!("{what}: does not parse: {e}"));
    let back = serde_json::to_value(&typed).unwrap();
    assert!(same_json(&original, &back), "{what}: round trip changed it\n  in:  {original}\n  out: {back}");
    typed
}

fn doc<T: DeserializeOwned + Serialize>(name: &str) -> T {
    parse_round_trip(name, &fixture(name))
}

#[test]
fn every_song_fixture_parses_rule_breaks_included() {
    let valid: Song = doc("song-valid.json");
    assert_eq!(valid.tempo_map[0].ts, TimeSig(4, 4));
    assert_eq!(valid.sections.len(), 7);

    let click_house: Song = doc("song-invalid-click-to-house.json");
    let click = click_house.stems.iter().find(|s| s.role == Some(StemRole::Click)).unwrap();
    assert!(click.house, "the rule break is kept for the rules to see");

    let overlap: Song = doc("song-invalid-sections-overlap.json");
    assert!(overlap.sections[2].start_sample < overlap.sections[1].end_sample);

    let unknown_group: Song = doc("song-invalid-unknown-group.json");
    assert!(unknown_group.stems.iter().any(|s| s.group.as_deref() == Some("gtr")));

    let review: Song = doc("song-needs-review.json");
    let cl = review.stems.iter().find(|s| s.id == "cl").unwrap();
    assert_eq!((cl.role, cl.group.as_deref(), cl.house), (None, None, false));
}

#[test]
fn library_setlist_and_midi_map_fixtures_parse() {
    let library: Library = doc("library-valid.json");
    assert_eq!(library.groups.len(), 8);

    let setlist: Setlist = doc("setlist-valid.json");
    assert_eq!(setlist.items[1].transition, Transition::AutoNext);
    assert_eq!(setlist.items[1].start_section.as_deref(), Some("intro"));

    let map: MidiMap = doc("midi-map-valid.json");
    assert_eq!(map.bindings.len(), 6);
    assert_eq!(map.bindings[0].action, MidiAction::PlayOrStop(TransportStop { when: StopWhen::Bar, fade_ms: None }));
    assert_eq!(
        map.bindings[4].action,
        MidiAction::JumpNextKind(JumpNextKind { kind: SectionKind::Chorus, at: JumpAt::Bar })
    );
    assert_eq!(map.bindings[5].matcher, MidiMatch { kind: MidiMsgType::Pc, channel: 16, number: None, min_value: None });
    assert_eq!(map.out.channel, 15);
}

#[test]
fn patch_fixtures_parse_and_a_client_confirmed_list_is_kept() {
    let valid: Patch = doc("patch-valid.json");
    assert_eq!(valid.confirmed, None);
    assert_eq!(valid.outputs.last().unwrap().source, Source::Solo);

    let needs_confirm: Patch = doc("patch-needs-confirm.json");
    let out9 = needs_confirm.outputs.iter().find(|o| o.out == 9).unwrap();
    assert_eq!((out9.kind, &out9.source), (OutputKind::House, &Source::Click));

    let client_confirmed: Patch = doc("patch-invalid-client-confirmed.json");
    let confirmed = client_confirmed.confirmed.expect("the client's confirmed list must survive parsing");
    assert_eq!((confirmed[0].out, &confirmed[0].source), (9, &Source::Click));
}

#[test]
fn every_valid_message_parses_into_client_msg() {
    let text = fixture("messages-valid.jsonl");
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let frame: ClientFrame = parse_round_trip(line, line);
        let wire_type: Value = serde_json::from_str::<Value>(line).unwrap()["type"].clone();
        assert_eq!(frame.msg.type_name(), wire_type, "{line}");
        assert_eq!(frame.v, 1);
    }
}

#[test]
fn invalid_messages_split_into_shape_errors_and_rule_breaks() {
    // Missing `v`, a malformed source id, a `tracks.set_group_mute` whose `on` is not a boolean and a
    // `transport.repeat` with an unknown mode are shape errors (no ClientFrame); range breaks parse and are left to
    // `protocol::decode_client`.
    let shape_errors = [
        "missing v",
        "unknown source id",
        "tracks.set_group_mute on is not a boolean",
        "transport.repeat with an unknown mode",
        "midi.learn without on",
    ];
    let text = fixture("messages-invalid.jsonl");
    let mut seen = 0;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let breaks = serde_json::from_str::<Value>(line).unwrap()["_breaks"].as_str().unwrap().to_string();
        let parsed = serde_json::from_str::<ClientFrame>(line);
        if shape_errors.contains(&breaks.as_str()) {
            assert!(parsed.is_err(), "{breaks}: must not parse");
        } else {
            assert!(parsed.is_ok(), "{breaks}: a range rule, must parse: {:?}", parsed.err());
        }
        seen += 1;
    }
    assert!(seen >= 19, "the fixture lost lines: {seen}");
}

#[test]
fn core_api_section_9_examples_parse() {
    let api = std::fs::read_to_string(contracts().join("CORE-API.md")).unwrap();
    let section = &api[api.find("## 9. Example payloads").expect("section 9")..];
    let block = &section[section.find("```json").unwrap() + 7..];
    let block = &block[..block.find("```").unwrap()];
    let mut client = 0;
    let mut server = 0;
    for line in block.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.contains(r#""...":"ROUTING.md""#) {
            continue; // a placeholder patch, not a patch
        }
        let ty = serde_json::from_str::<Value>(line).unwrap()["type"].as_str().unwrap().to_string();
        if CLIENT_TYPES.contains(&ty.as_str()) {
            parse_round_trip::<ClientFrame>(line, line);
            client += 1;
        } else {
            parse_round_trip::<ServerFrame>(line, line);
            server += 1;
        }
    }
    assert_eq!((client, server), (9, 9));
}

#[test]
fn valid_packets_decode_and_reencode_byte_identical() {
    let doc: Value = serde_json::from_str(&fixture("packets.json")).unwrap();
    let valid = doc["valid"].as_array().unwrap();
    assert_eq!(valid.len(), 2);
    for case in valid {
        let bytes = B64.decode(case["b64"].as_str().unwrap()).unwrap();
        let (header, pcm) = packet::decode(&bytes).unwrap_or_else(|e| panic!("{}: {e}", case["note"]));
        assert_eq!(packet::encode(&header, pcm).unwrap(), bytes, "{}", case["note"]);
    }
    let silence = B64.decode(valid[0]["b64"].as_str().unwrap()).unwrap();
    let (h, pcm) = packet::decode(&silence).unwrap();
    assert_eq!((h.silence(), h.frames, h.seq, pcm.len()), (true, 128, 7, 0));
    let audio = B64.decode(valid[1]["b64"].as_str().unwrap()).unwrap();
    let (h, pcm) = packet::decode(&audio).unwrap();
    assert_eq!((h.silence(), h.frames, h.seq, pcm.len(), audio.len()), (false, 128, 8, 512, 528));
}

#[test]
fn invalid_packets_are_rejected() {
    let doc: Value = serde_json::from_str(&fixture("packets.json")).unwrap();
    let invalid = doc["invalid"].as_array().unwrap();
    let errors: Vec<PacketError> = invalid
        .iter()
        .map(|case| packet::decode(&B64.decode(case["b64"].as_str().unwrap()).unwrap()).unwrap_err())
        .collect();
    assert_eq!(errors, vec![PacketError::Version(2), PacketError::Length { expected: 528, actual: 400 }]);
    assert_eq!(packet::decode(&[1, 0, 128]), Err(PacketError::TooShort { len: 3 }));
}

#[test]
fn pcm_out_of_range_and_nan_clamp_instead_of_wrapping() {
    let mut pcm = [0u8; 10];
    packet::write_pcm(&[2.0, -2.0, f32::NAN, 0.5, -1.0], &mut pcm);
    let mut back = [0f32; 5];
    packet::read_pcm(&pcm, &mut back);
    let s16: Vec<i16> = pcm.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    assert_eq!(s16, vec![32767, -32767, 0, 16384, -32767]);
    assert!(back.iter().all(|x| (-1.0..=1.0).contains(x)));
}

#[test]
fn source_ids_round_trip_and_garbage_is_refused() {
    for id in ["in:1", "in:12", "grp:drums", "click", "guide", "fx:reverb", "fx:delay", "house", "mix:ana", "solo"] {
        let source: Source = id.parse().unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!(source.to_string(), id);
    }
    for bad in ["channel 12", "in:0", "in:012", "in:", "in:x", "grp:", "grp:Drums", "fx:chorus", "mix:", "Click", ""] {
        assert!(bad.parse::<Source>().is_err(), "{bad:?} must be refused");
    }
}
