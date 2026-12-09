//! CORE-API 5.1, 5.3, 8: personal mixes, their ranges, applied values and "More me".
use std::collections::{BTreeMap, BTreeSet};
use wl_core::mixer::{master_gain, more_me, send_gains, Applied, MixState};
use wl_core::types::*;

fn src(s: &str) -> Source {
    s.parse().unwrap()
}

fn state() -> MixState {
    let mut st = MixState::new(BTreeMap::new());
    let known: BTreeSet<Source> =
        ["in:1", "in:2", "grp:drums", "click", "guide", "fx:reverb", "fx:delay"].iter().map(|s| src(s)).collect();
    st.set_known_sources(known);
    st.add("ana", -6.0);
    st.add("bob", -6.0);
    st
}

fn send(source: &str, db: Db) -> MixCmd {
    MixCmd::SetSend(SetSend { source: src(source), db })
}

fn master(db: Db) -> MixCmd {
    MixCmd::SetMaster(SetMaster { db })
}

#[test]
fn a_new_musician_starts_with_no_me_sources_its_ceiling_and_every_known_source() {
    let st = state();
    let mix = st.get("ana").unwrap();
    assert!(mix.me.is_empty());
    assert_eq!(mix.ceiling_db, -6.0);
    assert_eq!(mix.sends.len(), 7);
    assert!(mix.master_db.is_some_and(|db| db <= 0.0));
}

#[test]
fn a_new_mix_starts_at_master_0_with_sends_at_minus_6_and_the_effect_returns_off() {
    let mut st = state();
    st.set_known_sources(["in:1", "grp:drums", "click", "guide", "fx:reverb", "fx:delay", "house"].iter().map(|s| src(s)).collect());
    st.add("cy", -6.0);
    let mix = st.get("cy").unwrap();
    assert_eq!(mix.master_db, Some(0.0));
    for s in ["in:1", "grp:drums", "click", "guide"] {
        assert_eq!(mix.sends[&src(s)], SendState { db: Some(-6.0), mute: false, pan: 0.0 }, "{s}");
    }
    for s in ["fx:reverb", "fx:delay"] {
        assert_eq!(mix.sends[&src(s)].db, None, "{s} returns are off");
    }
    assert!(!mix.sends.contains_key(&src("house")), "house would double the groups: a client sets it");
    // A client may still use it.
    assert_eq!(st.apply("cy", &send("house", Some(-3.0))), Ok(Applied::Db(Some(-3.0))));
}

#[test]
fn sends_of_sources_the_patch_dropped_are_pruned_from_every_mix() {
    let mut st = state();
    st.set_known_sources(["in:1", "grp:drums", "click", "guide", "fx:reverb", "fx:delay"].iter().map(|s| src(s)).collect());
    st.prune_unknown();
    assert!(!st.get("ana").unwrap().sends.contains_key(&src("in:2")));
    assert!(!st.defaults()["ana"].sends.contains_key(&src("in:2")), "the default mix too");
    assert!(st.get("ana").unwrap().sends.contains_key(&src("in:1")));
}

#[test]
fn a_mix_lists_its_sends_in_the_order_of_their_wire_strings_whatever_the_enum_order() {
    let st = state();
    let json = serde_json::to_value(st.get("ana").unwrap()).unwrap();
    let text = serde_json::to_string(st.get("ana").unwrap()).unwrap();
    let keys: Vec<&String> = json["sends"].as_object().unwrap().keys().collect();
    let position = |k: &str| text.find(&format!("\"{k}\":{{")).unwrap();
    let in_text: Vec<usize> = keys.iter().map(|k| position(k)).collect();
    assert!(in_text.windows(2).all(|w| w[0] < w[1]), "state text and delta value list the sends in one order: {text}");
}

#[test]
fn send_levels_take_null_to_plus_10_and_reply_the_applied_value() {
    let mut st = state();
    assert_eq!(st.apply("ana", &send("in:1", Some(10.0))), Ok(Applied::Db(Some(10.0))));
    assert_eq!(st.apply("ana", &send("in:1", Some(-60.0))), Ok(Applied::Db(Some(-60.0))));
    assert_eq!(st.apply("ana", &send("in:1", None)), Ok(Applied::Db(None)));
    assert_eq!(st.apply("ana", &send("in:1", Some(10.1))), Err(ErrorCode::OutOfRange));
    assert_eq!(st.apply("ana", &send("in:1", Some(f32::INFINITY))), Err(ErrorCode::OutOfRange));
    assert_eq!(st.get("ana").unwrap().sends[&src("in:1")].db, None, "a refused value changes nothing");
}

#[test]
fn the_master_takes_null_to_0() {
    let mut st = state();
    assert_eq!(st.apply("ana", &master(Some(0.0))), Ok(Applied::Db(Some(0.0))));
    assert_eq!(st.apply("ana", &master(None)), Ok(Applied::Db(None)));
    assert_eq!(st.apply("ana", &master(Some(0.5))), Err(ErrorCode::OutOfRange));
    assert_eq!(st.get("ana").unwrap().master_db, None);
}

#[test]
fn pan_mute_tone_and_buffer_apply_and_pan_stays_in_minus_1_to_1() {
    let mut st = state();
    let pan = |pos| MixCmd::SetPan(SetPan { source: src("guide"), pos });
    assert_eq!(st.apply("ana", &pan(-1.0)), Ok(Applied::Pos(-1.0)), "the reply carries applied_pos");
    assert_eq!(st.apply("ana", &pan(1.01)), Err(ErrorCode::OutOfRange));
    assert_eq!(st.apply("ana", &pan(f32::NAN)), Err(ErrorCode::OutOfRange));
    st.apply("ana", &MixCmd::SetMute(SetMute { source: src("guide"), on: true })).unwrap();
    st.apply("ana", &MixCmd::SetTone(SetTone { tone: Tone::Warmer })).unwrap();
    st.apply("ana", &MixCmd::SetBuffer(SetBuffer { mode: BufferMode::Safer })).unwrap();
    let mix = st.get("ana").unwrap();
    assert_eq!((mix.sends[&src("guide")].pan, mix.sends[&src("guide")].mute), (-1.0, true));
    assert_eq!((mix.tone, mix.buffer), (Tone::Warmer, BufferMode::Safer));
}

#[test]
fn a_change_touches_only_that_musicians_mix() {
    let mut st = state();
    let bob = st.get("bob").unwrap().clone();
    st.apply("ana", &send("click", Some(6.0))).unwrap();
    st.apply("ana", &MixCmd::SetMe(SetMe { sources: vec![src("in:1")] })).unwrap();
    st.apply("ana", &MixCmd::MoreMe(MoreMe { step: 1 })).unwrap();
    assert_eq!(st.get("bob").unwrap(), &bob);
}

#[test]
fn unknown_and_output_only_sources_and_unknown_musicians_are_refused() {
    let mut st = state();
    assert_eq!(st.apply("ana", &send("grp:bass", Some(0.0))), Err(ErrorCode::UnknownSource), "not a known source");
    assert_eq!(st.apply("ana", &send("mix:bob", Some(0.0))), Err(ErrorCode::UnknownSource));
    assert_eq!(st.apply("ana", &send("solo", Some(0.0))), Err(ErrorCode::UnknownSource));
    assert_eq!(st.apply("ana", &MixCmd::SetMe(SetMe { sources: vec![src("in:1"), src("solo")] })), Err(ErrorCode::UnknownSource));
    assert!(st.get("ana").unwrap().me.is_empty());
    assert_eq!(st.apply("zoe", &master(Some(0.0))), Err(ErrorCode::NotFound));
}

#[test]
fn more_me_raises_me_2_db_and_lowers_every_other_send_1_db_inside_the_ranges() {
    let mut st = state();
    st.apply("ana", &send("in:1", Some(9.0))).unwrap();
    st.apply("ana", &send("in:2", Some(-4.0))).unwrap();
    st.apply("ana", &send("grp:drums", None)).unwrap();
    st.apply("ana", &MixCmd::SetMe(SetMe { sources: vec![src("in:1")] })).unwrap();
    assert_eq!(st.apply("ana", &MixCmd::MoreMe(MoreMe { step: 1 })), Ok(Applied::Done));
    let mix = st.get("ana").unwrap();
    assert_eq!(mix.sends[&src("in:1")].db, Some(10.0), "held at +10, not 11");
    assert_eq!(mix.sends[&src("in:2")].db, Some(-5.0));
    assert_eq!(mix.sends[&src("grp:drums")].db, None, "silence stays silence");
    st.apply("ana", &MixCmd::MoreMe(MoreMe { step: -1 })).unwrap();
    let mix = st.get("ana").unwrap();
    assert_eq!((mix.sends[&src("in:1")].db, mix.sends[&src("in:2")].db), (Some(8.0), Some(-4.0)));
}

#[test]
fn more_me_with_no_me_sources_is_not_found_and_a_bad_step_is_out_of_range() {
    let mut st = state();
    let before = st.get("ana").unwrap().clone();
    assert_eq!(st.apply("ana", &MixCmd::MoreMe(MoreMe { step: 1 })), Err(ErrorCode::NotFound));
    assert_eq!(st.get("ana").unwrap(), &before);
    let mut mix = before.clone();
    mix.me = vec![src("in:1")];
    assert_eq!(more_me(&mut mix, 2), Err(ErrorCode::OutOfRange));
    assert_eq!(more_me(&mut mix, 0), Err(ErrorCode::OutOfRange));
}

#[test]
fn reset_mix_restores_the_default_mix_and_set_default_saves_the_current_one() {
    let mut st = state();
    let created = st.get("ana").unwrap().clone();
    assert_eq!(st.defaults().get("ana"), Some(&created), "a new musician's default is the mix it was created with");
    st.apply("ana", &send("click", Some(8.0))).unwrap();
    st.apply("ana", &MixCmd::SetBuffer(SetBuffer { mode: BufferMode::Faster })).unwrap();
    st.set_ceiling("ana", -9.0).unwrap();
    assert_eq!(st.apply("ana", &MixCmd::ResetMix), Ok(Applied::Done));
    let reset = st.get("ana").unwrap();
    assert_eq!(reset.sends, created.sends);
    assert_eq!((reset.ceiling_db, reset.buffer), (-9.0, BufferMode::Faster), "keeps its safety ceiling and buffer");
    st.apply("ana", &send("click", Some(3.0))).unwrap();
    assert_eq!(st.apply("ana", &MixCmd::SetDefault), Ok(Applied::Done));
    st.apply("ana", &send("click", None)).unwrap();
    st.apply("ana", &MixCmd::ResetMix).unwrap();
    assert_eq!(st.get("ana").unwrap().sends[&src("click")].db, Some(3.0));
    assert_eq!(st.get("bob").unwrap().sends[&src("click")].db, Some(-6.0), "only that musician");
    assert_eq!(st.apply("zoe", &MixCmd::ResetMix), Err(ErrorCode::NotFound));
    assert_eq!(st.apply("zoe", &MixCmd::SetDefault), Err(ErrorCode::NotFound));
    st.remove("ana");
    assert!(st.defaults().get("ana").is_none());
}

#[test]
fn saved_defaults_come_back_and_a_musician_without_one_gets_its_mix() {
    let st = state();
    let mut mixes = st.all().clone();
    let mut defaults = st.defaults().clone();
    let mut louder = defaults["ana"].clone();
    louder.master_db = Some(0.0);
    defaults.insert("ana".into(), louder.clone());
    defaults.remove("bob");
    defaults.insert("gone".into(), louder.clone());
    mixes.get_mut("bob").unwrap().master_db = Some(-3.0);
    let back = MixState::with_defaults(mixes.clone(), defaults);
    assert_eq!(back.defaults().get("ana"), Some(&louder));
    assert_eq!(back.defaults().get("bob"), Some(&mixes["bob"]));
    assert!(back.defaults().get("gone").is_none());
}

#[test]
fn the_mix_ceiling_follows_safety_inside_the_limiter_range() {
    let mut st = state();
    assert_eq!(st.set_ceiling("ana", -12.0), Ok(()));
    assert_eq!(st.get("ana").unwrap().ceiling_db, -12.0);
    assert_eq!(st.set_ceiling("ana", 0.0), Ok(()));
    assert_eq!(st.set_ceiling("ana", -12.5), Err(ErrorCode::OutOfRange));
    assert_eq!(st.set_ceiling("ana", 0.5), Err(ErrorCode::OutOfRange));
    assert_eq!(st.set_ceiling("ana", f32::NAN), Err(ErrorCode::OutOfRange));
    assert_eq!(st.get("ana").unwrap().ceiling_db, 0.0);
    assert_eq!(st.set_ceiling("zoe", -6.0), Err(ErrorCode::NotFound));
}

#[test]
fn engine_gains_follow_level_mute_pan_and_master() {
    let mut st = state();
    st.apply("ana", &send("in:1", Some(0.0))).unwrap();
    let mix = st.get("ana").unwrap().clone();
    let [l, r] = send_gains(&mix, &src("in:1"));
    assert!((l - 0.7071).abs() < 1e-3 && (r - 0.7071).abs() < 1e-3, "constant power centre");
    st.apply("ana", &MixCmd::SetPan(SetPan { source: src("in:1"), pos: -1.0 })).unwrap();
    let [l, r] = send_gains(st.get("ana").unwrap(), &src("in:1"));
    assert!((l - 1.0).abs() < 1e-6 && r.abs() < 1e-6);
    st.apply("ana", &MixCmd::SetMute(SetMute { source: src("in:1"), on: true })).unwrap();
    assert_eq!(send_gains(st.get("ana").unwrap(), &src("in:1")), [0.0, 0.0]);
    st.apply("ana", &send("in:2", None)).unwrap();
    assert_eq!(send_gains(st.get("ana").unwrap(), &src("in:2")), [0.0, 0.0]);
    assert_eq!(send_gains(&mix, &src("in:9")), [0.0, 0.0], "a source the mix does not have");
    let mut m = mix.clone();
    m.master_db = None;
    assert_eq!(master_gain(&m), 0.0);
    m.master_db = Some(0.0);
    assert_eq!(master_gain(&m), 1.0);
    m.master_db = Some(-6.0);
    assert!((master_gain(&m) - 0.501).abs() < 1e-3);
    m.master_db = Some(12.0);
    assert_eq!(master_gain(&m), 1.0, "never above unity, whatever was saved");
}
