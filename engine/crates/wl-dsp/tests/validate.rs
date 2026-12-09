//! Chain validation and JSON save/load through the public API.
use wl_dsp::chain::CompileContext;
use wl_dsp::error::DspError;
use wl_dsp::model::*;
use wl_dsp::validate::{chain_from_json, chain_to_json, validate_chain};
use std::collections::BTreeMap;

fn module(id: &str) -> ModuleSpec {
    ModuleSpec {
        id: id.to_string(),
        type_id: "gain".to_string(),
        type_version: 1,
        flavor: None,
        source: ModuleSource::Internal,
        activity: Activity::Active,
        stereo: StereoMode::Linked,
        params: ParamMap::new(),
        key: Vec::new(),
    }
}

fn lane(id: &str, mods: Vec<ModuleSpec>) -> LaneSpec {
    LaneSpec { id: id.to_string(), name: format!("lane {id}"), mix_db: 0.0, modules: mods }
}

fn split(id: &str, lanes: Vec<LaneSpec>) -> ChainItem {
    ChainItem::Split { id: id.to_string(), lanes }
}

fn chain(items: Vec<ChainItem>) -> ChainSpec {
    let mut c = ChainSpec::empty("test");
    c.items = items;
    c
}

fn m(id: &str) -> ChainItem {
    ChainItem::Module { module: module(id) }
}

fn keyed(id: &str, key: KeyRef) -> ChainItem {
    let mut s = module(id);
    s.key = vec![KeySource { source: key, weight: 1.0 }];
    ChainItem::Module { module: s }
}

fn spec_with(id: &str, edit: impl FnOnce(&mut ModuleSpec)) -> ModuleSpec {
    let mut s = module(id);
    edit(&mut s);
    s
}

fn with(id: &str, edit: impl FnOnce(&mut ModuleSpec)) -> ChainItem {
    ChainItem::Module { module: spec_with(id, edit) }
}

fn ctx() -> CompileContext {
    let mut groups = BTreeMap::new();
    groups.insert("drums".to_string(), vec![0, 1]);
    groups.insert("empty".to_string(), vec![]);
    groups.insert("far".to_string(), vec![1, 9]);
    CompileContext { sample_rate: 48000, max_block: 256, channels: 1, engine_channels: 4, own_channel: 0, groups, fx: false }
}

fn problems(spec: &ChainSpec, context: Option<&CompileContext>) -> Vec<String> {
    match validate_chain(spec, context) {
        Err(DspError::InvalidSpec(p)) => p,
        other => panic!("expected InvalidSpec, got {other:?}"),
    }
}

fn two_lanes() -> Vec<LaneSpec> {
    vec![lane("a", vec![]), lane("b", vec![])]
}

#[test]
fn valid_chains_pass() {
    assert_eq!(validate_chain(&ChainSpec::empty("x"), None), Ok(()));
    let c = chain(vec![m("g1"), split("s", two_lanes()), keyed("k", KeyRef::Own)]);
    assert_eq!(validate_chain(&c, Some(&ctx())), Ok(()));
    // a key on the module's own channel is allowed
    let own = chain(vec![keyed("k", KeyRef::Channel { channel: 0 })]);
    assert_eq!(validate_chain(&own, Some(&ctx())), Ok(()));
    // mix below the floor is allowed (silent), the ceiling itself is allowed
    let mut l = two_lanes();
    l[0].mix_db = -200.0;
    l[1].mix_db = MAX_LANE_MIX_DB;
    assert_eq!(validate_chain(&chain(vec![split("s", l)]), None), Ok(()));
    // Board and Plugin sources are valid in a saved chain
    let b = chain(vec![with("b", |s| s.source = ModuleSource::Board { board: "x".into() })]);
    assert_eq!(validate_chain(&b, None), Ok(()));
}

#[test]
fn every_rule_is_reported_with_its_id() {
    let mut mix_hi = two_lanes();
    mix_hi[0].mix_db = 12.5;
    let mut mix_nan = two_lanes();
    mix_nan[1].mix_db = f32::NAN;
    let mut mix_inf = two_lanes();
    mix_inf[1].mix_db = f32::NEG_INFINITY;
    let mut dup_lane = two_lanes();
    dup_lane[1].id = "a".into();
    let mut empty_lane = two_lanes();
    empty_lane[0].id = String::new();
    let board_lane = vec![
        lane("a", vec![spec_with("bm", |s| s.source = ModuleSource::Board { board: "x".into() })]),
        lane("b", vec![]),
    ];
    let plugin_lane = vec![
        lane(
            "a",
            vec![spec_with("pm", |s| {
                s.source = ModuleSource::Plugin { format: "vst3".into(), vendor: "v".into(), version: "1".into() }
            })],
        ),
        lane("b", vec![]),
    ];
    let mut bad_schema = chain(vec![]);
    bad_schema.schema = 2;
    let mut no_name = chain(vec![]);
    no_name.name = String::new();
    let many: Vec<ChainItem> = (0..=MAX_MODULES_PER_CHAIN).map(|i| m(&format!("m{i}"))).collect();
    let lane_mods: Vec<ModuleSpec> = (0..MAX_MODULES_PER_CHAIN).map(|i| module(&format!("m{i}"))).collect();
    let two_keys = with("tk", |s| {
        s.key = vec![
            KeySource { source: KeyRef::Own, weight: 1.0 },
            KeySource { source: KeyRef::Own, weight: 1.0 },
        ]
    });
    let cases: Vec<(&str, ChainSpec, &str)> = vec![
        ("schema", bad_schema, "schema 2"),
        ("name", no_name, "name is empty"),
        ("empty module id", chain(vec![m("")]), "empty id"),
        ("dup module id", chain(vec![m("x"), m("x")]), "\"x\": duplicate"),
        ("dup id across lane", chain(vec![m("x"), split("s", vec![lane("a", vec![module("x")]), lane("b", vec![])])]), "\"x\": duplicate"),
        ("empty split id", chain(vec![split("", two_lanes())]), "split has an empty id"),
        ("dup split id", chain(vec![split("s", two_lanes()), split("s", two_lanes())]), "split \"s\": duplicate"),
        ("one lane", chain(vec![split("s", vec![lane("a", vec![])])]), "split \"s\": 1 lanes"),
        ("zero lanes", chain(vec![split("s", vec![])]), "split \"s\": 0 lanes"),
        ("five lanes", chain(vec![split("s", (0..5).map(|i| lane(&format!("l{i}"), vec![])).collect())]), "5 lanes"),
        ("empty lane id", chain(vec![split("s", empty_lane)]), "empty id"),
        ("dup lane id", chain(vec![split("s", dup_lane)]), "lane \"a\": duplicate lane id"),
        ("board in lane", chain(vec![split("s", board_lane)]), "module \"bm\": a lane holds internal"),
        ("plugin in lane", chain(vec![split("s", plugin_lane)]), "module \"pm\": a lane holds internal"),
        ("too many modules", chain(many), "33 modules"),
        ("too many with lanes", chain(vec![split("s", vec![lane("a", lane_mods), lane("b", vec![module("extra")])])]), "33 modules"),
        ("empty type", chain(vec![with("t", |s| s.type_id = String::new())]), "module \"t\": empty type_id"),
        ("two keys", chain(vec![two_keys]), "module \"tk\": 2 keys"),
        ("weight half", chain(vec![with("w", |s| s.key = vec![KeySource { source: KeyRef::Own, weight: 0.5 }])]), "module \"w\": key weight"),
        ("weight nan", chain(vec![with("w", |s| s.key = vec![KeySource { source: KeyRef::Own, weight: f32::NAN }])]), "module \"w\": key weight"),
        ("mix high", chain(vec![split("s", mix_hi)]), "lane \"a\": mix_db"),
        ("mix nan", chain(vec![split("s", mix_nan)]), "lane \"b\": mix_db"),
        ("mix -inf", chain(vec![split("s", mix_inf)]), "lane \"b\": mix_db"),
        ("param nan", chain(vec![with("p", |s| { s.params.insert("x".into(), ParamValue::Number(f64::NAN)); })]), "module \"p\": parameter \"x\""),
        ("param inf", chain(vec![with("p", |s| { s.params.insert("x".into(), ParamValue::Number(f64::INFINITY)); })]), "module \"p\": parameter \"x\""),
        ("param too big for f32", chain(vec![with("p", |s| { s.params.insert("x".into(), ParamValue::Number(1e300)); })]), "module \"p\": parameter \"x\""),
    ];
    for (name, spec, want) in cases {
        let p = problems(&spec, None);
        assert!(p.iter().any(|s| s.contains(want)), "case {name}: wanted {want:?} in {p:?}");
    }
}

#[test]
fn boundaries_are_allowed() {
    let at_max: Vec<ChainItem> = (0..MAX_MODULES_PER_CHAIN).map(|i| m(&format!("m{i}"))).collect();
    assert_eq!(validate_chain(&chain(at_max), None), Ok(()));
    let four: Vec<LaneSpec> = (0..MAX_LANES).map(|i| lane(&format!("l{i}"), vec![])).collect();
    assert_eq!(validate_chain(&chain(vec![split("s", four)]), None), Ok(()));
    let big = with("p", |s| {
        s.params.insert("x".into(), ParamValue::Number(f32::MAX as f64));
        s.params.insert("flag".into(), ParamValue::Flag(true));
        s.params.insert("text".into(), ParamValue::Text("t".into()));
    });
    assert_eq!(validate_chain(&chain(vec![big]), None), Ok(()));
    // same lane id in two different splits is fine; same id as a split is a different namespace
    let c = chain(vec![split("s1", two_lanes()), split("s2", two_lanes())]);
    assert_eq!(validate_chain(&c, None), Ok(()));
}

#[test]
fn context_rules_apply_only_with_a_context() {
    let cases: Vec<(&str, KeyRef, &str)> = vec![
        ("channel out", KeyRef::Channel { channel: 4 }, "key channel 4"),
        ("missing group", KeyRef::Group { group: "nope".into() }, "\"nope\" does not exist"),
        ("empty group", KeyRef::Group { group: "empty".into() }, "\"empty\" is empty"),
        ("member outside", KeyRef::Group { group: "far".into() }, "member 9"),
    ];
    for (name, key, want) in cases {
        let spec = chain(vec![keyed("k", key)]);
        assert_eq!(validate_chain(&spec, None), Ok(()), "case {name} without context");
        let p = problems(&spec, Some(&ctx()));
        assert!(p.iter().any(|s| s.contains("module \"k\"") && s.contains(want)), "case {name}: {p:?}");
    }
    // the mono rule needs a context too
    let mid_side = chain(vec![with("ms", |s| s.stereo = StereoMode::MidSide)]);
    assert_eq!(validate_chain(&mid_side, None), Ok(()), "case mono rule without context");
    let p = problems(&mid_side, Some(&ctx()));
    assert!(p.iter().any(|s| s.contains("module \"ms\"") && s.contains("mono strip")), "case mono rule: {p:?}");
    let last = chain(vec![keyed("k", KeyRef::Channel { channel: 3 }), keyed("g", KeyRef::Group { group: "drums".into() })]);
    assert_eq!(validate_chain(&last, Some(&ctx())), Ok(()));
    // a key inside a lane is checked too
    let in_lane = chain(vec![split(
        "s",
        vec![lane("a", vec![spec_with("lk", |s| s.key = vec![KeySource { source: KeyRef::Channel { channel: 7 }, weight: 1.0 }])]), lane("b", vec![])],
    )]);
    assert!(problems(&in_lane, Some(&ctx())).iter().any(|s| s.contains("\"lk\"")));
}

#[test]
fn all_problems_come_back_in_one_error() {
    let mut bad = chain(vec![m(""), m("x"), m("x"), split("s", vec![lane("a", vec![])])]);
    bad.schema = 9;
    bad.name = String::new();
    let p = problems(&bad, None);
    assert!(p.len() >= 5, "{p:?}");
    for want in ["schema 9", "name is empty", "empty id", "duplicate module id", "1 lanes"] {
        assert!(p.iter().any(|s| s.contains(want)), "missing {want:?} in {p:?}");
    }
}

fn full_chain() -> ChainSpec {
    let mut params = ParamMap::new();
    params.insert("gain_db".into(), ParamValue::Number(-3.5));
    params.insert("on".into(), ParamValue::Flag(true));
    params.insert("mode".into(), ParamValue::Text("fast".into()));
    let mut full = module("full");
    full.flavor = Some("vintage".into());
    full.activity = Activity::Bypassed;
    full.stereo = StereoMode::MidSide;
    full.params = params;
    full.key = vec![KeySource { source: KeyRef::Group { group: "drums".into() }, weight: 1.0 }];
    let mut chan = module("chan");
    chan.stereo = StereoMode::DualMono;
    chan.key = vec![KeySource { source: KeyRef::Channel { channel: 2 }, weight: 1.0 }];
    let mut own = module("own");
    own.activity = Activity::Off;
    own.key = vec![KeySource { source: KeyRef::Own, weight: 1.0 }];
    let mut board = module("board");
    board.source = ModuleSource::Board { board: "hw-1".into() };
    let mut plug = module("plug");
    plug.source = ModuleSource::Plugin { format: "vst3".into(), vendor: "acme".into(), version: "2.1".into() };
    let mut l1 = lane("fx", vec![own, module("inner")]);
    l1.mix_db = -6.25;
    let mut l2 = lane("dry", vec![]);
    l2.mix_db = MAX_LANE_MIX_DB;
    let mut l3 = lane("gone", vec![module("g3")]);
    l3.mix_db = -120.0;
    ChainSpec {
        schema: SCHEMA_VERSION,
        name: "full chain".into(),
        profile: Profile::Record,
        path: PathKind::Return,
        items: vec![
            ChainItem::Module { module: full },
            ChainItem::Module { module: chan },
            ChainItem::Module { module: board },
            ChainItem::Module { module: plug },
            split("par", vec![l1, l2, l3]),
        ],
    }
}

#[test]
fn full_chain_survives_a_json_round_trip_exactly() {
    let spec = full_chain();
    let text = chain_to_json(&spec).unwrap();
    assert_eq!(chain_from_json(&text).unwrap(), spec);
    // writing again gives the same text
    assert_eq!(chain_to_json(&chain_from_json(&text).unwrap()).unwrap(), text);
}

#[test]
fn save_and_load_reject_invalid_chains() {
    let mut bad = full_chain();
    bad.name = String::new();
    assert!(matches!(chain_to_json(&bad), Err(DspError::InvalidSpec(_))));
    let mut text = chain_to_json(&full_chain()).unwrap();
    text = text.replace("\"schema\": 1", "\"schema\": 2");
    match chain_from_json(&text) {
        Err(DspError::InvalidSpec(p)) => assert!(p.iter().any(|s| s.contains("schema 2"))),
        other => panic!("{other:?}"),
    }
}

#[test]
fn bad_json_is_invalid_spec() {
    let good = chain_to_json(&full_chain()).unwrap();
    let cases = [
        String::new(),
        "not json".to_string(),
        "{}".to_string(),
        good.replace("\"name\"", "\"nom\""),
        good.replace("\"profile\": \"record\"", "\"profile\": \"loud\""),
        good.replacen("{", "{\"extra\": 1,", 1),
        good[..good.len() / 2].to_string(),
    ];
    for t in cases {
        assert!(matches!(chain_from_json(&t), Err(DspError::InvalidSpec(_))), "text {t:.40}");
    }
}

#[test]
fn a_limiter_must_be_stereo_linked_with_no_key_in_every_chain() {
    let limiter = |id: &str, stereo: StereoMode, key: Option<KeyRef>| {
        let mut s = module(id);
        s.type_id = "limiter".to_string();
        s.stereo = stereo;
        s.key = key.map(|source| vec![KeySource { source, weight: 1.0 }]).unwrap_or_default();
        s
    };
    let ok = chain(vec![ChainItem::Module { module: limiter("l", StereoMode::Linked, None) }]);
    assert_eq!(validate_chain(&ok, Some(&ctx())), Ok(()));
    for stereo in [StereoMode::MidSide, StereoMode::DualMono] {
        for activity in [Activity::Active, Activity::Bypassed, Activity::Off] {
            let mut bad = limiter("lim", stereo, None);
            bad.activity = activity;
            let p = problems(&chain(vec![ChainItem::Module { module: bad }]), None);
            assert_eq!(p.len(), 1, "{stereo:?} {activity:?}: {p:?}");
            assert!(p[0].contains("\"lim\"") && p[0].contains("linked"), "{p:?}");
        }
        // Inside a lane too.
        let lanes = vec![lane("a", vec![limiter("deep", stereo, None)]), lane("b", vec![])];
        let p = problems(&chain(vec![split("s", lanes)]), None);
        assert!(p.len() == 1 && p[0].contains("\"deep\""), "{p:?}");
    }
    for key in [KeyRef::Own, KeyRef::Channel { channel: 1 }] {
        let p = problems(&chain(vec![ChainItem::Module { module: limiter("k", StereoMode::Linked, Some(key.clone())) }]), Some(&ctx()));
        assert!(p.len() == 1 && p[0].contains("\"k\"") && p[0].contains("key"), "{key:?}: {p:?}");
    }
    // A saved chain that breaks the rule does not load.
    let mut saved = ok.clone();
    if let ChainItem::Module { module } = &mut saved.items[0] {
        module.stereo = StereoMode::MidSide;
    }
    let text = serde_json::to_string(&saved).unwrap();
    assert!(matches!(chain_from_json(&text), Err(DspError::InvalidSpec(_))));
}

#[test]
fn a_mono_strip_refuses_any_stereo_mode_but_linked_for_every_activity() {
    let mut stereo_ctx = ctx();
    stereo_ctx.channels = 2;
    for (stereo, name) in [(StereoMode::DualMono, "dual_mono"), (StereoMode::MidSide, "mid_side")] {
        for activity in [Activity::Active, Activity::Bypassed, Activity::Off] {
            let edit = |s: &mut ModuleSpec| {
                s.stereo = stereo;
                s.activity = activity;
            };
            let top = chain(vec![with("x", edit)]);
            let want = format!("module \"x\": a mono strip needs stereo linked, not {name}");
            assert_eq!(problems(&top, Some(&ctx())), vec![want.clone()], "{name} {activity:?}");
            assert_eq!(validate_chain(&top, Some(&stereo_ctx)), Ok(()), "{name} {activity:?} on a stereo strip");
            assert_eq!(validate_chain(&top, None), Ok(()), "{name} {activity:?} with no context");
            let in_lane = chain(vec![split("s", vec![lane("a", vec![spec_with("x", edit)]), lane("b", vec![])])]);
            assert_eq!(problems(&in_lane, Some(&ctx())), vec![want], "{name} {activity:?} in a lane");
        }
    }
    let linked = chain(vec![m("x")]);
    assert_eq!(validate_chain(&linked, Some(&ctx())), Ok(()));
}
