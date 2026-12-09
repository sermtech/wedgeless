//! ROUTING section 2-4: patch rules, the house confirm book, house delay and the X32 default patch.
mod common;

use common::*;
use wl_core::library::default_library;
use wl_core::routing::*;
use wl_core::types::*;

fn ctx<'a>(groups: &'a [StemGroup], musicians: &'a [MusicianId]) -> RouteCtx<'a> {
    RouteCtx { caps: Some(DeviceCaps { inputs: 32, outputs: 32 }), groups, musicians }
}

fn out(out: u32, stereo: bool, kind: OutputKind, source: &str) -> PatchOutput {
    PatchOutput { out, stereo, kind, source: source.parse().unwrap() }
}

struct Fx {
    groups: Vec<StemGroup>,
    musicians: Vec<MusicianId>,
}

impl Fx {
    fn new() -> Self {
        Fx { groups: default_library().groups, musicians: vec!["ana".into()] }
    }
    fn ctx(&self) -> RouteCtx<'_> {
        ctx(&self.groups, &self.musicians)
    }
    fn check(&self, patch: &Patch) -> Result<PatchCheck, ErrorCode> {
        validate(patch, &self.ctx(), None)
    }
}

fn valid() -> Patch {
    doc("patch-valid.json")
}

fn with_output(o: PatchOutput) -> Patch {
    let mut p = valid();
    p.outputs.push(o);
    p
}

fn needs(check: Result<PatchCheck, ErrorCode>) -> Vec<u32> {
    match check {
        Ok(PatchCheck::NeedsConfirm { outputs, .. }) => outputs,
        other => panic!("expected needs_confirm, got {other:?}"),
    }
}

/// Confirms a needs-confirm patch through the book.
fn confirmed(fx: &Fx, patch: &Patch) -> ValidPatch {
    let Ok(PatchCheck::NeedsConfirm { patch, outputs }) = fx.check(patch) else { panic!("needs a confirm") };
    let mut book = ConfirmBook::new();
    book.issue("c-1".into(), patch, outputs, 0);
    book.redeem("c-1", 1, "2026-11-26T15:00:00Z").unwrap()
}

#[test]
fn the_patch_fixtures_give_their_rules() {
    let fx = Fx::new();
    let Ok(PatchCheck::Valid(v)) = fx.check(&valid()) else { panic!("patch-valid must be valid") };
    assert_eq!(v.patch(), &valid());
    assert_eq!(needs(fx.check(&doc("patch-needs-confirm.json"))), vec![9]);
    assert_eq!(fx.check(&doc("patch-invalid-client-confirmed.json")), Err(ErrorCode::BadMessage));
    let mut empty_list = valid();
    empty_list.confirmed = Some(vec![]);
    assert_eq!(fx.check(&empty_list), Err(ErrorCode::BadMessage), "sending confirmed at all is refused");
}

#[test]
fn click_guide_mix_and_solo_on_a_house_output_each_need_a_confirm() {
    let fx = Fx::new();
    for source in ["click", "guide", "mix:ana", "solo"] {
        assert_eq!(needs(fx.check(&with_output(out(9, false, OutputKind::House, source)))), vec![9], "{source}");
    }
    for source in ["grp:drums", "in:1", "fx:reverb"] {
        assert!(matches!(fx.check(&with_output(out(9, false, OutputKind::House, source))), Ok(PatchCheck::Valid(_))));
    }
    let mut two = with_output(out(9, true, OutputKind::House, "click"));
    two.outputs.push(out(12, false, OutputKind::House, "guide"));
    assert_eq!(needs(fx.check(&two)), vec![9, 12]);
}

#[test]
fn a_confirm_token_is_single_use_lasts_60_s_and_applies_only_its_own_patch() {
    let fx = Fx::new();
    let Ok(PatchCheck::NeedsConfirm { patch, outputs }) = fx.check(&doc("patch-needs-confirm.json")) else { panic!() };
    let mut book = ConfirmBook::new();
    book.issue("c-7f3a".into(), patch.clone(), outputs.clone(), 1_000);
    let applied = book.redeem("c-7f3a", 1_000 + 59_999, "2026-11-26T15:00:00Z").unwrap();
    let mut expected = patch.clone();
    expected.confirmed =
        Some(vec![Confirmation { out: 9, source: Source::Click, at: "2026-11-26T15:00:00Z".into() }]);
    assert_eq!(applied.patch(), &expected, "exactly the patch it was issued for, with the server's confirm");
    assert_eq!(book.redeem("c-7f3a", 1_001, "t"), Err(ErrorCode::NotFound), "single use");

    book.issue("c-late".into(), patch.clone(), outputs.clone(), 1_000);
    assert_eq!(book.redeem("c-late", 1_000 + 60_000, "t"), Err(ErrorCode::NotFound), "expired after 60 s");
    assert_eq!(book.redeem("c-late", 1_001, "t"), Err(ErrorCode::NotFound), "an expired token is gone");
    assert_eq!(book.redeem("nope", 0, "t"), Err(ErrorCode::NotFound));

    book.issue("c-old".into(), patch.clone(), outputs.clone(), 0);
    book.issue("c-new".into(), patch, outputs, 0);
    assert_eq!(book.redeem("c-old", 1, "t"), Err(ErrorCode::NotFound), "a newer needs_confirm replaces it");
    assert!(book.redeem("c-new", 1, "t").is_ok());
}

#[test]
fn a_confirm_carries_over_only_while_that_output_keeps_its_source() {
    let fx = Fx::new();
    let previous = confirmed(&fx, &doc("patch-needs-confirm.json"));
    let ctx = fx.ctx();
    let same: Patch = doc("patch-needs-confirm.json");
    let Ok(PatchCheck::Valid(kept)) = validate(&same, &ctx, Some(&previous)) else { panic!("the confirm carries over") };
    assert_eq!(confirms(kept.patch()).len(), 1);
    assert_eq!(confirms(kept.patch())[0].out, 9);

    let mut changed = same.clone();
    changed.outputs.last_mut().unwrap().source = Source::Guide;
    assert_eq!(needs(validate(&changed, &ctx, Some(&previous))), vec![9], "a changed source drops its confirm");
    let mut widened = same.clone();
    widened.outputs.last_mut().unwrap().stereo = true;
    assert_eq!(needs(validate(&widened, &ctx, Some(&previous))), vec![9], "stereo would also feed out 10");
    let mut moved = same.clone();
    moved.outputs.last_mut().unwrap().out = 11;
    assert_eq!(needs(validate(&moved, &ctx, Some(&previous))), vec![11]);
    let mut gone = same;
    gone.outputs.pop();
    let Ok(PatchCheck::Valid(v)) = validate(&gone, &ctx, Some(&previous)) else { panic!() };
    assert!(confirms(v.patch()).is_empty(), "no stale confirm for a removed output");
}

#[test]
fn stereo_outputs_use_two_numbers_and_every_number_is_used_once_inside_the_device() {
    let fx = Fx::new();
    // patch-valid has listen stereo on 31 (31 and 32).
    assert_eq!(fx.check(&with_output(out(32, false, OutputKind::House, "grp:drums"))), Err(ErrorCode::OutOfRange));
    assert_eq!(fx.check(&with_output(out(8, false, OutputKind::House, "grp:drums"))), Err(ErrorCode::OutOfRange));
    assert_eq!(fx.check(&with_output(out(0, false, OutputKind::House, "grp:drums"))), Err(ErrorCode::OutOfRange));
    let mut p = valid();
    p.outputs[0].stereo = true; // 1 and 2: 2 is already used
    assert_eq!(fx.check(&p), Err(ErrorCode::OutOfRange));
    let mut p = valid();
    p.outputs.last_mut().unwrap().out = 32; // stereo on 32 needs 33, outside a 32-output device
    assert_eq!(fx.check(&p), Err(ErrorCode::OutOfRange));
    let no_device = RouteCtx { caps: None, ..fx.ctx() };
    assert!(validate(&p, &no_device, None).is_ok(), "no device open: only internal rules");
}

#[test]
fn inputs_are_used_once_and_inside_the_device() {
    let fx = Fx::new();
    let mut p = valid();
    p.inputs.push(PatchInput { input: 6, name: "dup".into(), role: "other".into(), color: None, stereo: false });
    assert_eq!(fx.check(&p), Err(ErrorCode::BadMessage), "input 5 is stereo, so 6 is taken");
    let mut p = valid();
    p.inputs.push(PatchInput { input: 33, name: "far".into(), role: "other".into(), color: None, stereo: false });
    assert_eq!(fx.check(&p), Err(ErrorCode::OutOfRange));
}

#[test]
fn listen_carries_only_solo_and_monitor_only_a_musician_mix() {
    let fx = Fx::new();
    let mut p = valid();
    p.outputs.last_mut().unwrap().source = Source::Group("drums".into());
    assert_eq!(fx.check(&p), Err(ErrorCode::BadMessage));
    assert_eq!(fx.check(&with_output(out(20, false, OutputKind::Listen, "solo"))), Err(ErrorCode::BadMessage), "stereo + mono");
    let mut two_mono = valid();
    two_mono.outputs.last_mut().unwrap().stereo = false;
    two_mono.outputs.push(out(32, false, OutputKind::Listen, "solo"));
    assert!(matches!(fx.check(&two_mono), Ok(PatchCheck::Valid(_))));
    two_mono.outputs.push(out(30, false, OutputKind::Listen, "solo"));
    assert_eq!(fx.check(&two_mono), Err(ErrorCode::BadMessage), "three listen outputs");
    assert_eq!(fx.check(&with_output(out(20, false, OutputKind::Monitor, "click"))), Err(ErrorCode::BadMessage));
    assert!(matches!(fx.check(&with_output(out(20, true, OutputKind::Monitor, "mix:ana"))), Ok(PatchCheck::Valid(_))));
    assert_eq!(fx.check(&with_output(out(20, false, OutputKind::Monitor, "mix:zoe"))), Err(ErrorCode::UnknownSource));
}

#[test]
fn sources_must_exist_and_the_delay_block_and_schema_must_be_valid() {
    let fx = Fx::new();
    for source in ["grp:strings", "in:11", "in:6", "mix:zoe"] {
        assert_eq!(fx.check(&with_output(out(20, false, OutputKind::House, source))), Err(ErrorCode::UnknownSource), "{source}");
    }
    let mut p = valid();
    p.house_delay_ms = 100.5;
    assert_eq!(fx.check(&p), Err(ErrorCode::OutOfRange));
    p.house_delay_ms = -1.0;
    assert_eq!(fx.check(&p), Err(ErrorCode::OutOfRange));
    let mut p = valid();
    p.device.block = 512;
    assert_eq!(fx.check(&p), Err(ErrorCode::OutOfRange));
    let mut p = valid();
    p.schema = 2;
    assert_eq!(fx.check(&p), Err(ErrorCode::BadMessage));
}

#[test]
fn a_saved_patch_keeps_its_confirms_and_names_them_in_a_danger_alert() {
    let fx = Fx::new();
    let saved = confirmed(&fx, &doc("patch-needs-confirm.json")).into_patch();
    let (patch, alert) = load_saved(saved.clone(), &fx.ctx()).unwrap();
    assert_eq!(patch.patch(), &saved);
    let alert = alert.expect("an alert");
    assert_eq!((alert.level, alert.text.as_str()), (AlertLevel::Danger, "click is patched to the house on out 9"));
    let (_, none) = load_saved(valid(), &fx.ctx()).unwrap();
    assert_eq!(none, None);
    // A saved click on the house without a confirm, or with a confirm for another source, is never applied.
    assert_eq!(load_saved(doc("patch-needs-confirm.json"), &fx.ctx()).err(), Some(ErrorCode::NeedsConfirm));
    let mut stale = saved;
    stale.outputs.last_mut().unwrap().source = Source::Guide;
    assert_eq!(load_saved(stale, &fx.ctx()).err(), Some(ErrorCode::NeedsConfirm));
}

#[test]
fn the_house_delay_rounds_to_whole_samples() {
    assert_eq!(house_delay_samples(8.0), 384);
    assert_eq!(house_delay_samples(7.99), 384);
    assert_eq!(house_delay_samples(0.0), 0);
    assert_eq!(house_delay_samples(100.0), 4800);
    assert_eq!(house_delay_samples(f32::NAN), 0);
}

#[test]
fn the_x32_default_patch_routes_the_8_groups_to_the_house_and_31_32_to_listen() {
    let fx = Fx::new();
    let device = valid().device;
    let p = default_x32_patch(device, &fx.groups);
    assert_eq!(p.inputs.iter().map(|i| i.input).collect::<Vec<_>>(), (1..=16).collect::<Vec<_>>());
    let house: Vec<(u32, String)> =
        p.outputs.iter().filter(|o| o.kind == OutputKind::House).map(|o| (o.out, o.source.to_string())).collect();
    assert_eq!(house.len(), 8);
    assert_eq!(house[0], (1, "grp:drums".to_string()));
    assert_eq!(house[7], (8, "grp:other".to_string()));
    assert!(p.outputs.contains(&out(31, true, OutputKind::Listen, "solo")));
    assert_eq!(p.house_delay_ms, 8.0);
    assert!(matches!(fx.check(&p), Ok(PatchCheck::Valid(_))));
}

fn device_caps(inputs: u32, outputs: u32) -> RouteCtx<'static> {
    // The default library's groups live as long as the test process.
    let groups: &'static [StemGroup] = Box::leak(default_library().groups.into_boxed_slice());
    RouteCtx { caps: Some(DeviceCaps { inputs, outputs }), groups, musicians: &[] }
}

#[test]
fn the_default_patch_fits_the_device_it_is_made_for() {
    let groups = default_library().groups;
    let device = valid().device;
    for (inputs, outputs) in [(32, 32), (2, 2), (2, 4), (16, 9), (16, 10), (8, 12), (1, 1)] {
        let p = default_patch(device.clone(), &groups, DeviceCaps { inputs, outputs });
        let ctx = device_caps(inputs, outputs);
        assert!(matches!(validate(&p, &ctx, None), Ok(PatchCheck::Valid(_))), "{inputs} x {outputs}: {p:?}");
    }
    let sources = |outputs: u32| -> Vec<(u32, bool, OutputKind, String)> {
        default_patch(device.clone(), &groups, DeviceCaps { inputs: 2, outputs })
            .outputs
            .iter()
            .map(|o| (o.out, o.stereo, o.kind, o.source.to_string()))
            .collect()
    };
    assert_eq!(sources(2), vec![(1, true, OutputKind::House, "house".to_string())], "2 outputs: the house mix on 1-2");
    assert_eq!(sources(4), vec![(1, true, OutputKind::House, "house".to_string()), (3, true, OutputKind::Listen, "solo".to_string())]);
    let ten = sources(10);
    assert_eq!(ten.len(), 9, "8 groups and listen");
    assert_eq!(ten[8], (9, true, OutputKind::Listen, "solo".to_string()), "listen on the last pair");
    assert_eq!(default_patch(device.clone(), &groups, DeviceCaps { inputs: 2, outputs: 2 }).inputs.len(), 2, "only the inputs the device has");
}

#[test]
fn house_on_a_house_output_needs_no_confirm_and_an_output_beyond_the_device_is_out_of_range() {
    let fx = Fx::new();
    let p = with_output(out(9, true, OutputKind::House, "house"));
    assert!(matches!(fx.check(&p), Ok(PatchCheck::Valid(_))), "the house mix is not click or guide");
    let small = device_caps(16, 2);
    assert_eq!(validate(&p, &small, None).unwrap_err(), ErrorCode::OutOfRange);
    assert!(problem(&p, &small).unwrap().contains("outside the device"), "the message names the rule");
}

#[test]
fn a_saved_patch_that_no_longer_fits_the_device_is_refitted_with_a_danger_alert() {
    let groups = default_library().groups;
    let saved = default_x32_patch(valid().device, &groups);
    let small = device_caps(2, 2);
    let (fitted, alert) = refit(&saved, &small).expect("outputs 1-8 and 31 do not fit 2 outputs");
    assert_eq!(alert.level, AlertLevel::Danger);
    assert!(alert.text.contains("2 outputs"), "{}", alert.text);
    assert!(matches!(validate(&fitted, &small, None), Ok(PatchCheck::Valid(_))));
    assert_eq!(fitted.house_delay_ms, saved.house_delay_ms);
    assert!(refit(&saved, &ctx(&groups, &[])).is_none(), "a patch that fits is left alone");
    let mut twice = saved.clone();
    twice.outputs.push(out(1, false, OutputKind::House, "click"));
    assert!(refit(&twice, &ctx(&groups, &[])).is_none(), "an output used twice is not a device problem");
}

#[test]
fn a_problem_names_the_rule_that_is_broken() {
    let fx = Fx::new();
    let mut p = valid();
    p.inputs.push(PatchInput { input: 17, name: "x".into(), role: "other".into(), color: None, stereo: true });
    p.inputs.push(PatchInput { input: 18, name: "y".into(), role: "other".into(), color: None, stereo: false });
    let text = problem(&p, &fx.ctx()).expect("a stereo input 17 and an input 18");
    assert!(text.contains("input 18") && !text.contains("confirmed"), "{text}");
    let mut sent = valid();
    sent.confirmed = Some(Vec::new());
    assert_eq!(problem(&sent, &fx.ctx()).unwrap(), "confirmed is written by the server only");
    assert_eq!(problem(&valid(), &fx.ctx()), None);
}
