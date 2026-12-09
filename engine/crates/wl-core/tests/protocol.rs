//! CORE-API section 3-5: decoding a client frame gives the message or the error the rule names.
mod common;

use common::*;
use serde_json::Value;
use wl_core::protocol::{decode_client, encode_server};
use wl_core::types::*;

fn code(text: &str) -> (ErrorCode, Option<i64>) {
    let e = decode_client(text).expect_err(text);
    (e.code, e.re)
}

#[test]
fn every_valid_fixture_message_decodes() {
    for line in fixture("messages-valid.jsonl").lines().filter(|l| !l.trim().is_empty()) {
        let frame = decode_client(line).unwrap_or_else(|e| panic!("{line}: {e:?}"));
        let ty = serde_json::from_str::<Value>(line).unwrap()["type"].as_str().unwrap().to_string();
        assert_eq!(frame.msg.type_name(), ty);
    }
}

#[test]
fn every_invalid_fixture_message_gets_the_error_its_breaks_field_names() {
    let mut seen = 0;
    for line in fixture("messages-invalid.jsonl").lines().filter(|l| !l.trim().is_empty()) {
        let doc: Value = serde_json::from_str(line).unwrap();
        let breaks = doc["_breaks"].as_str().unwrap();
        let expected = match breaks {
            "missing v" | "tracks.set_group_mute on is not a boolean" | "tracks.set_stem with neither db nor mute" => {
                ErrorCode::BadMessage
            }
            "unknown source id" => ErrorCode::UnknownSource,
            "set_master db above 0"
            | "safety ceiling outside the limiter range -12..0"
            | "set_send db above +10"
            | "house delay above 100"
            | "more_me step not +1 or -1"
            | "fade length above 15000"
            | "fade length below 500"
            | "player fade length below 500"
            | "tracks.set_stem db above +10"
            | "pad db above 0"
            | "pad key not a key name"
            | "cue pack is not a folder name" => ErrorCode::OutOfRange,
            "setlist.select with both index and item_id"
            | "transport.repeat with an unknown mode"
            | "midi.learn without on"
            | "fade_ms with another kind of stop" => ErrorCode::BadMessage,
            other => panic!("a new _breaks rule needs its code here: {other}"),
        };
        assert_eq!(code(line), (expected, doc["id"].as_i64()), "{breaks}");
        seen += 1;
    }
    assert!(seen >= 19, "the fixture lost lines: {seen}");
}

#[test]
fn envelope_errors_keep_the_connection_usable_and_name_the_id() {
    assert_eq!(code("not json"), (ErrorCode::BadMessage, None));
    assert_eq!(code("[1,2]"), (ErrorCode::BadMessage, None));
    assert_eq!(code(r#"{"v":"1","type":"ping","id":3,"t_client":1}"#), (ErrorCode::BadMessage, Some(3)));
    assert_eq!(code(r#"{"v":1,"id":3}"#), (ErrorCode::BadMessage, Some(3)), "type missing");
    assert_eq!(code(r#"{"v":1,"type":"ping","id":"x","t_client":1}"#), (ErrorCode::BadMessage, None));
    assert_eq!(code(r#"{"v":2,"type":"ping","id":4,"t_client":1}"#), (ErrorCode::VersionUnsupported, Some(4)));
    assert_eq!(
        code(r#"{"v":18446744073709551615,"type":"ping","t_client":1}"#),
        (ErrorCode::VersionUnsupported, None)
    );
    assert!(decode_client(r#"{"v":0,"type":"ping","t_client":1}"#).is_ok(), "v - 1 is accepted");
    assert_eq!(code(r#"{"v":1,"type":"transport.rewind","id":5}"#), (ErrorCode::UnknownType, Some(5)));
    assert_eq!(code(r#"{"v":1,"type":"join","id":6}"#), (ErrorCode::BadMessage, Some(6)), "field missing");
    assert_eq!(code(r#"{"v":1,"type":"set_tone","id":7,"tone":"loud"}"#), (ErrorCode::BadMessage, Some(7)));
    let frame = decode_client(r#"{"v":1,"type":"join","id":8,"musician_id":"ana","colour":"red"}"#).unwrap();
    assert_eq!(frame.id, Some(8), "unknown fields are ignored");
}

#[test]
fn sources_must_be_source_ids_and_mixes_never_take_output_only_sources() {
    let unknown = |text| code(text).0 == ErrorCode::UnknownSource;
    assert!(unknown(r#"{"v":1,"type":"set_me","id":1,"sources":["in:1","vocals"]}"#));
    assert!(unknown(r#"{"v":1,"type":"mix.set_mute","id":1,"musician_id":"ana","source":"in:0","on":true}"#));
    assert!(unknown(r#"{"v":1,"type":"set_send","id":1,"source":"mix:bob","db":0}"#));
    assert!(unknown(r#"{"v":1,"type":"set_pan","id":1,"source":"solo","pos":0}"#));
    assert!(unknown(r#"{"v":1,"type":"solo.set","id":1,"source":"solo","musician_id":null,"on":true}"#));
    // The house sum has no per-musician view (CORE-API 11, 2026-11-27 wave 2).
    assert_eq!(
        code(r#"{"v":1,"type":"solo.set","id":1,"source":"house","musician_id":"ana","on":true}"#),
        (ErrorCode::BadMessage, Some(1))
    );
    assert!(unknown(r#"{"v":1,"type":"set_send","id":1,"source":"mix:bob","db":0}"#));
    // The desk's "Listen to whole mix": a solo may name a musician's mix (CORE-API 11).
    let frame = decode_client(r#"{"v":1,"type":"solo.set","id":1,"source":"mix:bob","musician_id":null,"on":true}"#).unwrap();
    assert_eq!(frame.msg.type_name(), "solo.set");
    assert!(decode_client(r#"{"v":1,"type":"set_pan","id":1,"source":"house","pos":0}"#).is_ok(), "house is a mix source");
    let patch = fixture("patch-valid.json").replace("\"grp:drums\"", "\"drums\"");
    assert!(unknown(&format!(r#"{{"v":1,"type":"routing.set","id":1,"patch":{patch}}}"#)));
}

#[test]
fn values_outside_their_ranges_are_out_of_range() {
    let cases = [
        r#"{"v":1,"type":"mix.set_send","id":1,"musician_id":"ana","source":"in:1","db":10.5}"#,
        r#"{"v":1,"type":"mix.set_master","id":1,"musician_id":"ana","db":0.1}"#,
        r#"{"v":1,"type":"set_pan","id":1,"source":"in:1","pos":1.5}"#,
        r#"{"v":1,"type":"safety.set","id":1,"ceiling_db":0.5}"#,
        r#"{"v":1,"type":"safety.set","id":1,"safe_start_db":-41}"#,
        r#"{"v":1,"type":"safety.set","id":1,"fade_in_ms":499}"#,
        r#"{"v":1,"type":"safety.set","id":1,"fade_in_ms":10001}"#,
        r#"{"v":1,"type":"house.set_delay","id":1,"ms":-1}"#,
        r#"{"v":1,"type":"tracks.set_group_level","id":1,"group":"drums","db":6.5}"#,
        r#"{"v":1,"type":"pin","id":1,"role":"leader","pin":"12345"}"#,
        r#"{"v":1,"type":"pin","id":1,"role":"leader","pin":"12345a"}"#,
        r#"{"v":1,"type":"pins.set","id":1,"engineer_pin":"1234567"}"#,
        r#"{"v":1,"type":"more_me","id":1,"step":0}"#,
        r#"{"v":1,"type":"strip.set_fx_send","id":1,"input":3,"fx":"reverb","db":6.5}"#,
        r#"{"v":1,"type":"strip.set_fx_send","id":1,"input":0,"fx":"delay","db":0}"#,
        r#"{"v":1,"type":"settings.set","id":1,"band_password":"  "}"#,
        r#"{"v":1,"type":"settings.set","id":1,"band_password":"abcdefghijklmnopqrstuvwxyz0123456"}"#,
    ];
    for text in cases {
        assert_eq!(code(text), (ErrorCode::OutOfRange, Some(1)), "{text}");
    }
    let edges = [
        r#"{"v":1,"type":"set_send","source":"in:1","db":10}"#,
        r#"{"v":1,"type":"set_master","db":null}"#,
        r#"{"v":1,"type":"safety.set","ceiling_db":-12,"safe_start_db":-40,"fade_in_ms":500}"#,
        r#"{"v":1,"type":"safety.set","ceiling_db":0,"safe_start_db":0,"fade_in_ms":10000}"#,
        r#"{"v":1,"type":"house.set_delay","ms":100}"#,
        r#"{"v":1,"type":"tracks.set_group_level","group":"drums","db":6}"#,
        r#"{"v":1,"type":"more_me","step":-1}"#,
        r#"{"v":1,"type":"pin","role":"engineer","pin":"012345"}"#,
        r#"{"v":1,"type":"strip.set_fx_send","input":3,"fx":"delay","db":6}"#,
        r#"{"v":1,"type":"strip.set_fx_send","input":3,"fx":"reverb","db":null}"#,
        r#"{"v":1,"type":"settings.set","band_password":"abcdefghijklmnopqrstuvwxyz012345"}"#,
        r#"{"v":1,"type":"join","musician_id":"ana","password":"grace42"}"#,
    ];
    for text in edges {
        assert!(decode_client(text).is_ok(), "{text}");
    }
}

#[test]
fn a_group_mute_is_a_stage_command_for_the_leader_and_the_engineer() {
    // CORE-API 11 (2026-11-30): `tracks.set_group_mute` sits beside `tracks.set_group_level`, so the stage lock covers
    // it and the MIDI map may use it; `on` is a boolean, so anything else is a shape error.
    let mute = |on: bool| Some(LeaderCmd::SetGroupMute(GroupMute { group: "drums".into(), on }));
    let on = decode_client(r#"{"v":1,"type":"tracks.set_group_mute","id":1,"group":"drums","on":true}"#).unwrap();
    assert_eq!(on.msg.class(), MsgClass::Stage);
    assert_eq!(on.msg.leader_cmd(), mute(true));
    let off = decode_client(r#"{"v":1,"type":"tracks.set_group_mute","id":2,"group":"drums","on":false}"#).unwrap();
    assert_eq!(off.msg.leader_cmd(), mute(false));
    let not_a_bool = r#"{"v":1,"type":"tracks.set_group_mute","id":3,"group":"drums","on":"yes"}"#;
    assert_eq!(code(not_a_bool), (ErrorCode::BadMessage, Some(3)));
    let no_on = r#"{"v":1,"type":"tracks.set_group_mute","id":4,"group":"drums"}"#;
    assert_eq!(code(no_on), (ErrorCode::BadMessage, Some(4)));
}

#[test]
fn the_wave_b_messages_decode_into_their_mix_commands() {
    let reset = decode_client(r#"{"v":1,"type":"reset_mix","id":1}"#).unwrap();
    assert_eq!(reset.msg.class(), MsgClass::OwnMix);
    assert_eq!(reset.msg.mix_cmd(), Some((None, MixCmd::ResetMix)));
    let default = decode_client(r#"{"v":1,"type":"mix.set_default","id":2,"musician_id":"ana"}"#).unwrap();
    assert_eq!(default.msg.class(), MsgClass::Desk);
    assert_eq!(default.msg.mix_cmd(), Some((Some("ana"), MixCmd::SetDefault)));
    let tone = decode_client(r#"{"v":1,"type":"mix.set_tone","id":3,"musician_id":"ana","tone":"brighter"}"#).unwrap();
    assert_eq!(tone.msg.mix_cmd(), Some((Some("ana"), MixCmd::SetTone(SetTone { tone: Tone::Brighter }))));
    assert_eq!(code(r#"{"v":1,"type":"mix.set_tone","id":4,"musician_id":"ana","tone":"loud"}"#).0, ErrorCode::BadMessage);
    assert_eq!(code(r#"{"v":1,"type":"mix.set_default","id":5}"#).0, ErrorCode::BadMessage);
    assert_eq!(code(r#"{"v":1,"type":"strip.set_fx_send","id":6,"input":3,"fx":"chorus","db":0}"#).0, ErrorCode::BadMessage);
}

#[test]
fn a_setlist_select_names_the_item_by_index_or_by_id_and_only_one_of_them() {
    let by_id = r#"{"v":1,"type":"setlist.select","id":1,"setlist_id":"2026-11-29","item_id":"i2"}"#;
    assert_eq!(
        decode_client(by_id).unwrap().msg,
        ClientMsg::SetlistSelect(SetlistSelect {
            setlist_id: "2026-11-29".into(),
            index: None,
            item_id: Some("i2".into())
        })
    );
    let by_index = r#"{"v":1,"type":"setlist.select","id":2,"setlist_id":"2026-11-29","index":1}"#;
    assert_eq!(
        decode_client(by_index).unwrap().msg,
        ClientMsg::SetlistSelect(SetlistSelect { setlist_id: "2026-11-29".into(), index: Some(1), item_id: None })
    );
    let neither = r#"{"v":1,"type":"setlist.select","id":3,"setlist_id":"2026-11-29"}"#;
    assert_eq!(code(neither), (ErrorCode::BadMessage, Some(3)));
    let both = r#"{"v":1,"type":"setlist.select","id":4,"setlist_id":"2026-11-29","index":1,"item_id":"i2"}"#;
    assert_eq!(code(both), (ErrorCode::BadMessage, Some(4)));
}

#[test]
fn the_transport_push_and_the_next_item_name_the_item() {
    let info = TransportInfo { item_id: Some("i2".into()), ..Default::default() };
    let push = serde_json::to_value(ServerMsg::Transport(info)).unwrap();
    assert_eq!((push["type"].as_str(), push["item_id"].as_str()), (Some("transport"), Some("i2")), "{push}");
    let cued = serde_json::to_value(ServerMsg::Transport(TransportInfo::default())).unwrap();
    assert_eq!(cued["item_id"], Value::Null, "a cued song has no item: null, not absent");
    // A start that waits for its audio says so; any other leaves it out (CORE-API 11, 2026-11-30).
    assert!(cued.get("waiting").is_none(), "{cued}");
    let waits = serde_json::to_value(ServerMsg::Transport(TransportInfo { waiting: true, ..Default::default() })).unwrap();
    assert_eq!(waits["waiting"], Value::Bool(true), "{waits}");
    for (push, waiting) in [(cued, false), (waits, true)] {
        let Ok(ServerMsg::Transport(info)) = serde_json::from_value(push) else { panic!("a transport push") };
        assert_eq!(info.waiting, waiting);
    }
    let next = serde_json::to_value(Pending::NextItem { index: 1, item_id: "i2".into(), song_id: "a".into() }).unwrap();
    assert_eq!((next["type"].as_str(), next["item_id"].as_str()), (Some("next_item"), Some("i2")), "{next}");
}

#[test]
fn pushes_use_the_change_log_wire_shapes() {
    let to_value = |msg: ServerMsg| serde_json::from_str::<Value>(&encode_server(&msg)).unwrap();
    let pending = |p: Pending| serde_json::to_value(p).unwrap();
    let next = pending(Pending::NextItem { index: 1, item_id: "i2".into(), song_id: "a".into() });
    assert_eq!(next["type"], "next_item");
    assert_eq!(next["item_id"], "i2");
    assert_eq!(pending(Pending::Loop { section_id: "s".into(), at_sample: 9 })["type"], "loop");
    assert_eq!(pending(Pending::VampExit { section_id: "s".into(), at_sample: 9 })["type"], "vamp_exit");
    // A queue entry is `{id, type, by, bars_left, ...}`, one flat object (CORE-API 11, 2026-11-30).
    let jump = QueueEntry::Jump {
        id: 7,
        by: Some("Ana (leader)".into()),
        bars_left: Some(1),
        section_id: "chorus-2".into(),
        at_sample: 3_568_000,
    };
    let entry = serde_json::to_value(&jump).unwrap();
    assert_eq!(
        (entry["type"].as_str(), entry["id"].as_u64(), entry["bars_left"].as_i64()),
        (Some("jump"), Some(7), Some(1)),
        "{entry}"
    );
    assert_eq!((entry["section_id"].as_str(), entry["by"].as_str()), (Some("chorus-2"), Some("Ana (leader)")));
    assert_eq!(serde_json::from_value::<QueueEntry>(entry).unwrap(), jump);
    let repeat = RepeatInfo { section_id: "chorus-2".into(), mode: RepeatMode::Keep, passes: 2 };
    let value = serde_json::to_value(&repeat).unwrap();
    assert_eq!((value["mode"].as_str(), value["passes"].as_u64()), (Some("keep"), Some(2)), "{value}");
    let mut ok = OkReply::new(5);
    ok.applied_pos = Some(-0.5);
    assert_eq!(to_value(ServerMsg::Ok(ok))["applied_pos"], -0.5);
    assert!(to_value(ServerMsg::Ok(OkReply::new(5))).get("applied_pos").is_none());
    let wrong = Rejection::from(ErrorCode::PasswordWrong).into_reply(Some(2));
    assert_eq!(to_value(ServerMsg::Error(wrong))["code"], "password_wrong");

    let engineer = r#"{"v":1,"type":"meters","inputs":{"1":-12.5,"2":null},"groups":{"drums":-6.0},"group_sources":{"drums":-3.0},"mixes":{"ana":[-10.0,-11.0]},"limiter_gr":{"ana":-1.5}}"#;
    let phone = r#"{"v":1,"type":"meters","sources":{"in:1":-20.0,"click":null},"mix":[-9.0,null]}"#;
    let stats = r#"{"v":1,"type":"stats","phones":[{"musician_id":"ana","buffer_ms":40.0,"underruns":0,"lost":1,"rtt_ms":8.0,"output_latency_ms":null,"latency_ms":47.5,"last_seen":1000}]}"#;
    for text in [engineer, phone, stats] {
        let frame: ServerFrame = serde_json::from_str(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        let back = serde_json::to_value(&frame).unwrap();
        let original: Value = serde_json::from_str(text).unwrap();
        assert_eq!(back, original, "round trip");
    }
    let ServerFrame { msg: ServerMsg::Meters(MetersPush::Engineer(m)), .. } = serde_json::from_str(engineer).unwrap() else {
        panic!("engineer form")
    };
    assert_eq!((m.inputs[&1], m.inputs[&2]), (Some(-12.5), None));
    // The house and the ears of a group are metered apart (CORE-API 11, 2026-11-30).
    assert_eq!((m.groups[&"drums".to_string()], m.group_sources[&"drums".to_string()]), (Some(-6.0), Some(-3.0)));
    let ServerFrame { msg: ServerMsg::Meters(MetersPush::Phone(p)), .. } = serde_json::from_str(phone).unwrap() else {
        panic!("phone form")
    };
    assert_eq!(p.sources[&Source::Click], None);
}

#[test]
fn server_frames_carry_the_protocol_version() {
    let text = encode_server(&ServerMsg::Pong(Pong { t_client: 1u64.into(), t_server_us: 2 }));
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!((doc["v"].as_u64(), doc["type"].as_str()), (Some(1), Some("pong")));
}

#[test]
fn a_fresh_state_has_the_safety_defaults_the_default_midi_map_and_no_faded_ears() {
    let fresh = SavedState::fresh();
    assert_eq!(fresh.schema, 1);
    assert_eq!(fresh.safety.default, Safety { ceiling_db: -6.0, safe_start_db: -20.0, fade_in_ms: 4000 });
    assert!(!fresh.ears_faded && !fresh.stage_locked);
    assert!(fresh.musicians.is_empty() && fresh.patch.is_none() && fresh.pins.leader.is_none());
    assert_eq!(fresh.midi.map, doc::<MidiMap>("midi-map-valid.json"));
    assert_eq!((fresh.midi.in_port.as_deref(), fresh.midi.out_port.as_deref()), (None, None));
    assert_eq!((fresh.fx.reverb.flavor, fresh.fx.delay.flavor), (ReverbFlavor::Room, DelayFlavor::Clean));
    assert!(fresh.default_mixes.is_empty());
    let back: SavedState = serde_json::from_str(&serde_json::to_string(&fresh).unwrap()).unwrap();
    assert_eq!(back, fresh, "state.json round trip");
    let mut older = serde_json::to_value(&fresh).unwrap();
    older.as_object_mut().unwrap().remove("default_mixes");
    older.as_object_mut().unwrap().remove("band_password");
    let old: SavedState = serde_json::from_value(older).expect("a state.json from before default mixes loads");
    assert!(old.default_mixes.is_empty());
    assert_eq!(old.band_password, None, "a state.json from before band passwords loads (the server then makes one)");
}

#[test]
fn exclusive_is_flexasios_setting_only() {
    // CORE-API 11, 2026-11-27 wave 2 (ROUTING 1): cpal opens a WASAPI endpoint in shared mode only and another driver
    // decides for itself, so only the ASIO driver "FlexASIO" takes the field.
    let select = |driver: &str, name: &str, exclusive: &str| {
        format!(
            r#"{{"v":1,"type":"device.select","id":1,"device":{{"driver":"{driver}","input_name":"{name}","output_name":"{name}","block":128,"exclusive":{exclusive}}}}}"#
        )
    };
    for value in ["true", "false", "null"] {
        let frame = decode_client(&select("asio", "FlexASIO", value)).unwrap_or_else(|e| panic!("{value}: {e:?}"));
        let ClientMsg::DeviceSelect(m) = frame.msg else { panic!("device.select") };
        assert_eq!(m.device.exclusive, value.parse::<bool>().ok());
    }
    assert_eq!(code(&select("wasapi", "Speakers", "true")), (ErrorCode::BadMessage, Some(1)));
    assert_eq!(code(&select("asio", "X-USB", "false")), (ErrorCode::BadMessage, Some(1)));
    assert_eq!(code(&select("coreaudio", "Mac Output", "true")), (ErrorCode::BadMessage, Some(1)));
    // Absent (every patch file and message from before this field) is null: the driver's own file decides.
    let frame = decode_client(
        r#"{"v":1,"type":"device.select","id":2,"device":{"driver":"asio","input_name":"X-USB","output_name":"X-USB","block":128}}"#,
    )
    .unwrap();
    let ClientMsg::DeviceSelect(m) = frame.msg else { panic!("device.select") };
    assert_eq!(m.device.exclusive, None);
    // The old patch fixture still parses and writes back without the field.
    let patch: Patch = doc("patch-valid.json");
    assert_eq!(patch.device.exclusive, None);
    assert!(!serde_json::to_string(&patch).unwrap().contains("exclusive"));
}

#[test]
fn a_jump_names_exactly_one_of_a_section_and_a_block_and_a_seek_one_position_kind() {
    // CORE-API 11, 2026-11-30 player phase 5.
    let one = |text: &str| decode_client(text).map(|f| f.msg.type_name().to_string());
    assert_eq!(one(r#"{"v":1,"type":"transport.jump","block_id":"b-2","at":"bar"}"#), Ok("transport.jump".into()));
    assert_eq!(one(r#"{"v":1,"type":"transport.seek","arr_position":480000}"#), Ok("transport.seek".into()));
    assert_eq!(
        code(r#"{"v":1,"type":"transport.jump","section_id":"a","block_id":"b","at":"bar"}"#),
        (ErrorCode::BadMessage, None)
    );
    assert_eq!(code(r#"{"v":1,"type":"transport.jump","at":"bar"}"#), (ErrorCode::BadMessage, None));
    assert_eq!(
        code(r#"{"v":1,"type":"transport.seek","position":1,"arr_position":2}"#),
        (ErrorCode::BadMessage, None)
    );
    assert_eq!(code(r#"{"v":1,"type":"transport.seek"}"#), (ErrorCode::BadMessage, None));
}

#[test]
fn a_device_status_from_before_the_plain_words_still_loads() {
    // CORE-API 11, 2026-11-30: `message` and `opened` may be absent, and are left out when they are empty.
    let old: DeviceStatus = serde_json::from_str(r#"{"ok":false,"reason":"lost"}"#).expect("an old device status loads");
    assert_eq!((old.ok, old.reason, old.message, old.opened), (false, Some(DeviceErrorReason::Lost), None, None));
    let now = DeviceStatus { ok: true, reason: None, message: None, opened: None };
    assert_eq!(serde_json::to_string(&now).unwrap(), r#"{"ok":true,"reason":null}"#);
    let open = DeviceStatus { ok: true, reason: None, message: None, opened: Some("Speakers".into()) };
    assert_eq!(serde_json::to_string(&open).unwrap(), r#"{"ok":true,"reason":null,"opened":"Speakers"}"#);
}
