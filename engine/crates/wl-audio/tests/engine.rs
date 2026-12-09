//! wl-audio behaviour at its public entry points, rendered offline on a NullBackend (CORE-API 6-8, ROUTING 1-3,
//! SONG-PACKAGE 4, MIDI.md 3).
mod common;

use bytes::Bytes;
use common::*;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};
use wl_audio::{EngineCommand, EngineEvent};
use wl_core::midi::Cue;
use wl_core::packet::{FLAG_DISCONTINUITY, FLAG_FADE, FLAG_SILENCE};
use wl_core::routing::ValidPatch;
use wl_core::types::*;

const CEILING_6: f32 = 0.501_187_2; // -6 dBFS
const LSB: f32 = 1.0 / 32_767.0;

/// `transport.jump` by section (an arrangement block is named instead by `block_id`).
fn jump_to(section: &str, at: JumpAt) -> TransportCmd {
    TransportCmd::Jump(TransportJump { section_id: Some(section.into()), block_id: None, at })
}

fn cue_and_play(rig: &Rig, song: &str) -> (wl_audio::ReplyRx, wl_audio::ReplyRx) {
    let cue = rig.transport(TransportCmd::Cue(TransportCue { song_id: song.into(), from_section: None }));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    (cue, play)
}

fn accepted(rx: wl_audio::ReplyRx) {
    rx.blocking_recv().expect("engine answers").expect("transport command accepted");
}

/// One stereo drum stem with an impulse at frame 1000, the group on mono house output 1.
fn impulse_rig(name: &str, delay_ms: f32) -> Rig {
    let lib = temp_dir(name);
    let s = song("imp", 48_000, 120.0, &[], vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |f, _| if f == 1000 { 1.0 } else { 0.0 });
    let st = state(patch(vec![], vec![output(1, false, OutputKind::House, "grp:drums")], delay_ms), &[]);
    Rig::new(st, catalog(vec![s], vec![]), lib, 0, 1, no_input())
}

#[test]
fn a_stem_on_a_house_output_arrives_exactly_the_house_delay_later() {
    for (delay_ms, expected) in [(8.0, 1000 + 384), (0.0, 1000)] {
        let rig = impulse_rig("delay", delay_ms);
        let (cue, play) = cue_and_play(&rig, "imp");
        let out = rig.render(40);
        accepted(cue);
        accepted(play);
        let hits: Vec<usize> = out.iter().enumerate().filter(|(_, x)| **x != 0.0).map(|(i, _)| i).collect();
        assert_eq!(hits, vec![expected], "house delay {delay_ms} ms");
        rig.shutdown();
    }
}

#[test]
fn click_and_guide_reach_a_house_output_only_with_a_server_confirm() {
    let lib = temp_dir("confirm");
    let stems = vec![
        stem("click", StemRole::Click, None, false, 1),
        stem("guide", StemRole::Guide, None, false, 1),
        stem("drums", StemRole::Drums, Some("drums"), true, 2),
    ];
    let s = song("cg", 192_000, 120.0, &[("all", SectionKind::Verse, 0, 192_000)], stems);
    write_stem(&lib, &s, "click", |_, _| 0.25);
    write_stem(&lib, &s, "guide", |_, _| 0.5);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    let outputs = vec![
        output(1, false, OutputKind::House, "click"),
        output(2, false, OutputKind::House, "guide"),
        output(3, false, OutputKind::House, "grp:drums"),
    ];
    let unconfirmed = patch(vec![], outputs, 0.0);
    let ana = mix(&[("click", 0.0)], 0.0);
    let st = state(unconfirmed.clone(), &[("ana", ana, safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![s], vec![setlist("set", "cg", 1)]), lib, 0, 3, no_input());
    let mut phone = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let first = SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None };
    let select = rig.transport(TransportCmd::Select(first));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    // One bar of count-in at 120 bpm (2 s), then 1 s of the song.
    let out = rig.render(1125);
    accepted(select);
    accepted(play);
    assert!(channel(&out, 3, 0).iter().all(|x| *x == 0.0), "click (count-in and stem) on a house output without a confirm");
    assert!(channel(&out, 3, 1).iter().all(|x| *x == 0.0), "guide on a house output without a confirm");
    assert!(channel(&out, 3, 2)[100_000..].iter().all(|x| *x > 0.1), "the song plays on the house");
    let ears = packets(&mut phone, 1125);
    let count_in: Vec<f32> = ears[..700].iter().flat_map(|(_, s)| s.clone()).collect();
    assert!(peak(&count_in) > 0.01, "the count-in reaches the ears");

    let confirmed = ValidPatch::for_tests(confirmed(unconfirmed, &[(1, "click"), (2, "guide")]));
    rig.ok(EngineCommand::SetPatch(confirmed));
    let out = rig.render(100);
    let click = channel(&out, 3, 0);
    let guide = channel(&out, 3, 1);
    assert!(click[200..].iter().all(|x| (*x - 0.25).abs() < 0.01), "confirmed click on out 1: {}", click[200]);
    assert!(guide[200..].iter().all(|x| (*x - 0.5).abs() < 0.01), "confirmed guide on out 2: {}", guide[200]);
    rig.shutdown();
}

#[test]
fn the_click_on_its_own_reaches_the_ears_and_never_the_house() {
    // No song plays: the click is the engine's own, into the count-in's buffer (CORE-API 11, 2026-11-30 phase 3).
    let outputs = vec![output(1, false, OutputKind::House, "house")];
    let ana_mix = mix(&[("click", 0.0)], 0.0);
    let ben_mix = mix(&[("house", 0.0)], 0.0);
    let ana = ("ana", ana_mix, safety(-6.0, 500));
    let ben = ("ben", ben_mix, safety(-6.0, 500));
    let st = state(patch(vec![], outputs, 0.0), &[ana, ben]);
    let rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("click-only"), 0, 1, no_input());
    let mut ana = rig.engine.phone_audio("ana");
    let mut ben = rig.engine.phone_audio("ben");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ben".into() });
    let click = rig.transport(TransportCmd::Click(TransportClick { on: true, bpm: Some(120.0), beats: Some(4) }));
    let out = rig.render(200);
    accepted(click);
    assert!(out.iter().all(|x| *x == 0.0), "the house output is exactly silent through the click");
    let ears: Vec<f32> = packets(&mut ana, 200).iter().flat_map(|(_, s)| s.clone()).collect();
    assert!(peak(&ears) > 0.01, "a musician's ear hears the click through its click send");
    let sum: Vec<f32> = packets(&mut ben, 200).iter().flat_map(|(_, s)| s.clone()).collect();
    assert!(sum.iter().all(|x| *x == 0.0), "the house sum carries no click");
    rig.shutdown();
}

/// Two musicians hearing input 1 (a 375 Hz sine: one period per packet), each on a mono monitor output.
fn two_ears(name: &str, amp: f32, fade_in_ms: u32) -> Rig {
    let p = patch(vec![input(1, false)], two_monitors(), 8.0);
    let m = mix(&[("in:1", 0.0)], 0.0);
    let st = state(p, &[("ana", m.clone(), safety(-6.0, fade_in_ms)), ("ben", m, safety(-6.0, fade_in_ms))]);
    Rig::new(st, catalog(vec![], vec![]), temp_dir(name), 1, 3, Box::new(move |f, _| sine(f, 375.0, amp)))
}

fn two_monitors() -> Vec<PatchOutput> {
    vec![output(1, false, OutputKind::Monitor, "mix:ana"), output(2, false, OutputKind::Monitor, "mix:ben")]
}

fn level(p: &[(wl_core::packet::Header, Vec<f32>)]) -> f32 {
    rms(&p.iter().flat_map(|(_, s)| s.clone()).collect::<Vec<f32>>())
}

#[test]
fn fade_all_ears_silences_every_phone_and_monitor_within_1000_ms_and_stays_latched_for_a_joining_phone() {
    let rig = two_ears("fade", 0.2, 500);
    let mut ana = rig.engine.phone_audio("ana");
    let mut ben = rig.engine.phone_audio("ben");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ben".into() });
    let out = rig.render(300);
    let steady = level(&packets(&mut ana, 300)[290..]);
    let monitor_steady = block_rms(&channel(&out, 3, 0), 299);
    packets(&mut ben, 300);
    assert!(steady > 0.05, "ana hears input 1 before the fade");

    rig.ok(EngineCommand::FadeAllEars);
    let out = rig.render(450);
    // The fade ends at 48000 samples; the limiter's look-ahead adds 80; block 376 starts at 48128.
    for (name, rx) in [("ana", &mut ana), ("ben", &mut ben)] {
        let p = packets(rx, 450);
        assert!(p[100].0.flags & FLAG_SILENCE == 0 && p[100].0.flags & FLAG_FADE != 0, "{name}: mid-fade packet");
        assert!(p[376..].iter().all(|(h, _)| h.flags & FLAG_SILENCE != 0), "{name}: silent after 1000 ms");
    }
    for ch in 0..2 {
        assert!(channel(&out, 3, ch)[376 * BLOCK..].iter().all(|x| *x == 0.0), "monitor output {} silent after 1000 ms", ch + 1);
    }

    // While faded: a new phone, a phone that reconnects and a monitor's first patch all stay silent.
    rig.ok(EngineCommand::AddMusician { musician_id: "cy".into(), mix: mix(&[("in:1", 0.0)], 0.0), safety: safety(-6.0, 500) });
    let mut cy = rig.engine.phone_audio("cy");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "cy".into() });
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let mut three = two_monitors();
    three.push(output(3, false, OutputKind::Monitor, "mix:cy"));
    rig.ok(EngineCommand::SetPatch(ValidPatch::for_tests(patch(vec![input(1, false)], three, 8.0))));
    let out = rig.render(375);
    assert!(packets(&mut cy, 375).iter().all(|(h, _)| h.flags & FLAG_SILENCE != 0), "a phone that joins while faded stays silent");
    assert!(packets(&mut ana, 375).iter().all(|(h, _)| h.flags & FLAG_SILENCE != 0), "ana stays faded when her phone reconnects");
    assert!(out.iter().all(|x| *x == 0.0), "every monitor stays silent: ana's after her phone reconnects, cy's first patch");
    packets(&mut ben, 375);

    rig.ok(EngineCommand::UnfadeAllEars);
    let out = rig.render(8);
    for (name, rx) in [("ana", &mut ana), ("cy", &mut cy)] {
        let p = packets(rx, 8);
        let start = db(level(&p[2..4]) / steady);
        assert!((-21.5..=-18.5).contains(&start), "{name} comes back through safe start: {start:.2} dB");
    }
    for (name, ch) in [("ana", 0), ("ben", 1), ("cy", 2)] {
        let side = channel(&out, 3, ch);
        let start = db(rms(&side[2 * BLOCK..4 * BLOCK]) / monitor_steady);
        assert!((-21.5..=-18.5).contains(&start), "{name}'s monitor comes back through safe start: {start:.2} dB");
    }
    rig.shutdown();
}

/// Ana's mix (input 1, a 375 Hz sine) on her phone, on monitor output 1 and, soloed whole, on listen output 2. The device
/// is the Windows default one, which opens while it has an `endpoint`.
fn ana_everywhere(name: &str, ears_faded: bool, endpoint: Option<&str>) -> (Rig, mpsc::Receiver<Bytes>) {
    let outputs = vec![output(1, false, OutputKind::Monitor, "mix:ana"), output(2, false, OutputKind::Listen, "solo")];
    let mut p = patch(vec![input(1, false)], outputs, 8.0);
    p.device = windows_default();
    let mut st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500))]);
    st.ears_faded = ears_faded;
    let sine_in = Box::new(|f, _| sine(f, 375.0, 0.1));
    let rig = Rig::on_windows_default(st, catalog(vec![], vec![]), temp_dir(name), 1, 2, sine_in, endpoint);
    let ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.ok(EngineCommand::Solo(SoloSet { source: "mix:ana".parse().unwrap(), musician_id: None, on: true }));
    (rig, ana)
}

/// Every packet that has come, at least `n` of them (none follows for 100 ms).
fn all_packets(rx: &mut mpsc::Receiver<Bytes>, n: usize) -> Vec<(wl_core::packet::Header, Vec<f32>)> {
    let mut p = packets(rx, n);
    let mut last = Instant::now();
    while last.elapsed() < Duration::from_millis(100) {
        match rx.try_recv() {
            Ok(b) => {
                p.push(decode(&b));
                last = Instant::now();
            }
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    p
}

fn device_lost(rig: &mut Rig) {
    rig.driver.lose_device();
    wait_event(&mut rig.events, 5, |e| matches!(e, EngineEvent::Device { status, .. } if !status.ok).then_some(()));
}

fn device_back(rig: &mut Rig) {
    rig.driver.restore_device();
    wait_event(&mut rig.events, 6, |e| matches!(e, EngineEvent::Device { status, .. } if status.ok).then_some(()));
}

fn device_selected_again(rig: &mut Rig) {
    rig.ok(EngineCommand::SelectDevice(windows_default()));
}

/// What is wrong with a rig of `ana_everywhere` whose ears are faded and whose device has just started: nothing may be
/// heard anywhere; brought back, every listener comes through the safe start.
fn faded_until_brought_back(rig: &Rig, ana: &mut mpsc::Receiver<Bytes>) -> Vec<String> {
    let mut wrong = Vec::new();
    all_packets(ana, 0);
    let out = rig.render(450);
    let heard = all_packets(ana, 450);
    let mut phone: Vec<f32> = heard.iter().flat_map(|(_, s)| s.clone()).collect();
    for (who, side) in [("monitor", channel(&out, 2, 0)), ("listen", channel(&out, 2, 1)), ("phone", std::mem::take(&mut phone))] {
        if let Some(at) = side.iter().position(|x| *x != 0.0) {
            wrong.push(format!("{who}: heard at sample {at} while faded, peak {:.4}", peak(&side)));
        }
    }
    rig.ok(EngineCommand::UnfadeAllEars);
    let out = rig.render(250);
    let heard = all_packets(ana, 250);
    let phone = [level(&heard[2..4]), level(&heard[240..250])];
    let of = |ch: usize| {
        let side = channel(&out, 2, ch);
        [block_rms(&side, 2), block_rms(&side, 249)]
    };
    for (who, [start, full]) in [("monitor", of(0)), ("listen", of(1)), ("phone", phone)] {
        let rise = db(start / full);
        if full < 0.02 || !(-21.5..=-18.5).contains(&rise) {
            wrong.push(format!("{who}: brought back it starts {rise:.2} dB under its level {full:.4}"));
        }
    }
    wrong
}

#[test]
fn faded_ears_stay_silent_through_every_restart_and_come_back_only_through_safe_start() {
    // CORE-API 8 and 11 (2026-12-01): "Fade all ears" holds through a device loss and every restart, on the phone, the
    // monitor output and the listen output; only "Bring ears back" makes anything heard again.
    let fade = || EngineCommand::FadeAllEars;
    type Restart = fn(&mut Rig);
    let restarts: [(&str, Restart); 6] = [
        ("faded while the device is lost", |rig| {
            device_lost(rig);
            rig.ok(EngineCommand::FadeAllEars);
            device_back(rig);
        }),
        ("faded just before the device is lost", |rig| {
            rig.ok(EngineCommand::FadeAllEars);
            rig.render(10);
            device_lost(rig);
            device_back(rig);
        }),
        ("faded, and the device asks for no block before it is lost", |rig| {
            rig.ok(EngineCommand::FadeAllEars);
            device_lost(rig);
            device_back(rig);
        }),
        ("faded just before a device.select", |rig| {
            rig.ok(EngineCommand::FadeAllEars);
            rig.render(10);
            device_selected_again(rig);
        }),
        ("faded, and the device asks for no block before a device.select", |rig| {
            rig.ok(EngineCommand::FadeAllEars);
            device_selected_again(rig);
        }),
        ("faded while a device that asks for nothing leaves no room for the command", |rig| {
            for _ in 0..4096 {
                rig.send(EngineCommand::SetMix { musician_id: "ana".into(), mix: mix(&[("in:1", 0.0)], 0.0) });
            }
            rig.ok(EngineCommand::FadeAllEars);
            device_selected_again(rig);
        }),
    ];
    let mut wrong = Vec::new();
    for (what, restart) in restarts {
        let (mut rig, mut ana) = ana_everywhere("faded-restart", false, Some("Speakers"));
        let out = rig.render(400);
        assert!(block_rms(&channel(&out, 2, 0), 399) > 0.02 && block_rms(&channel(&out, 2, 1), 399) > 0.02, "heard before the fade");
        restart(&mut rig);
        wrong.extend(faded_until_brought_back(&rig, &mut ana).into_iter().map(|w| format!("{what}: {w}")));
        rig.shutdown();
    }

    // Faded before any device has opened: the first one that opens is silent too.
    let (mut rig, mut ana) = ana_everywhere("faded-first-open", false, None);
    rig.ok(fade());
    rig.driver.set_default_endpoint(Some("Speakers"));
    device_back(&mut rig);
    wrong.extend(faded_until_brought_back(&rig, &mut ana).into_iter().map(|w| format!("the first device that opens: {w}")));
    rig.shutdown();

    // Faded ears were saved: the engine starts silent and stays silent through a loss.
    let (mut rig, mut ana) = ana_everywhere("faded-saved", true, Some("Speakers"));
    let out = rig.render(300);
    let heard = all_packets(&mut ana, 300);
    if peak(&out) != 0.0 || heard.iter().any(|(h, _)| h.flags & FLAG_SILENCE == 0) {
        wrong.push("the engine starts with faded ears saved: heard".into());
    }
    device_lost(&mut rig);
    device_back(&mut rig);
    wrong.extend(faded_until_brought_back(&rig, &mut ana).into_iter().map(|w| format!("faded ears saved, then a loss: {w}")));
    rig.shutdown();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn join_and_reconnect_start_20_db_down_and_fade_in_over_4000_ms() {
    // A phone-only mix (no monitor output: one would carry the mix without a phone).
    let p = patch(vec![input(1, false)], vec![], 8.0);
    let st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), Safety::DEFAULT)]);
    let rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("join"), 1, 1, Box::new(|f, _| sine(f, 375.0, 0.1)));
    let mut ana = rig.engine.phone_audio("ana");
    rig.render(10);
    assert!(packets(&mut ana, 10).iter().all(|(h, _)| h.flags & FLAG_SILENCE != 0), "silent before the phone joins");

    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.render(1600);
    let p = packets(&mut ana, 1600);
    let levels: Vec<f32> = p.iter().map(|(_, s)| rms(s)).collect();
    let full = levels[1560..].iter().sum::<f32>() / 40.0;
    let at = |k: usize| db(levels[k] / full);
    assert!((-20.5..=-19.5).contains(&at(2)), "joined at {:.2} dB", at(2));
    assert!((-10.5..=-9.5).contains(&at(750)), "half way (2000 ms) at {:.2} dB", at(750));
    assert!(at(1510).abs() < 0.1, "4000 ms later at full level: {:.2} dB", at(1510));
    assert!(levels[2..1500].windows(2).all(|w| w[1] >= w[0] * 0.999), "the fade-in only rises");
    assert!(p[2].0.flags & FLAG_FADE != 0 && p[1560].0.flags & FLAG_FADE == 0, "the fade flag follows the fade-in");

    rig.ok(EngineCommand::PhoneLeft { musician_id: "ana".into() });
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.render(8);
    let again = packets(&mut ana, 8);
    let start = db(rms(&again[2].1) / full);
    assert!((-20.5..=-19.5).contains(&start), "a reconnect starts at {start:.2} dB again");
    rig.shutdown();
}

#[test]
fn the_limiter_holds_each_musicians_ceiling_with_a_12_db_hot_input() {
    let outputs = vec![output(1, false, OutputKind::Monitor, "mix:ana"), output(2, false, OutputKind::Monitor, "mix:ben")];
    let p = patch(vec![input(1, false)], outputs, 8.0);
    let m = mix(&[("in:1", 0.0)], 0.0);
    let st = state(p, &[("ana", m.clone(), safety(-6.0, 500)), ("ben", m, safety(-12.0, 500))]);
    // +12 dBFS: a 375 Hz sine of peak 4.0.
    let rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("limiter"), 1, 2, Box::new(|f, _| sine(f, 375.0, 4.0)));
    let mut ana = rig.engine.phone_audio("ana");
    let mut ben = rig.engine.phone_audio("ben");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ben".into() });
    let out = rig.render(400);
    for (name, rx, ceiling, ch) in [("ana", &mut ana, CEILING_6, 0), ("ben", &mut ben, 0.251_188_6, 1)] {
        let p = packets(rx, 400);
        let all: Vec<f32> = p.iter().flat_map(|(_, s)| s.clone()).collect();
        assert!(peak(&all) <= ceiling + LSB, "{name}: packets peak {} above the ceiling {ceiling}", peak(&all));
        let late: Vec<f32> = p[300..].iter().flat_map(|(_, s)| s.clone()).collect();
        assert!(peak(&late) > ceiling * 0.85, "{name}: the mix is hot ({})", peak(&late));
        let monitor = channel(&out, 2, ch);
        assert!(peak(&monitor) <= ceiling * 1.0001, "{name}: monitor output peak {} above {ceiling}", peak(&monitor));
    }
    // A lowered ceiling holds on the phone stream and on the monitor output.
    rig.ok(EngineCommand::SetSafety { musician_id: "ana".into(), safety: safety(-12.0, 500) });
    let out = rig.render(100);
    let ceiling = 0.251_188_6;
    let late: Vec<f32> = packets(&mut ana, 100)[5..].iter().flat_map(|(_, s)| s.clone()).collect();
    assert!(peak(&late) <= ceiling + LSB && peak(&late) > ceiling * 0.85, "ana's packets at the new ceiling: {}", peak(&late));
    let monitor = &channel(&out, 2, 0)[5 * BLOCK..];
    assert!(peak(monitor) <= ceiling * 1.0001 && peak(monitor) > ceiling * 0.85, "ana's monitor at the new ceiling: {}", peak(monitor));
    packets(&mut ben, 100);
    rig.shutdown();
}

/// Two musicians on inputs 1 (375 Hz) and 2 (750 Hz).
fn two_inputs(name: &str) -> Rig {
    let p = patch(vec![input(1, false), input(2, false)], vec![], 8.0);
    let m = mix(&[("in:1", 0.0), ("in:2", -6.0)], 0.0);
    let st = state(p, &[("ana", m.clone(), safety(-6.0, 500)), ("ben", m, safety(-6.0, 500))]);
    let input: InputFn = Box::new(|f, ch| if ch == 0 { sine(f, 375.0, 0.1) } else { sine(f, 750.0, 0.1) });
    Rig::new(st, catalog(vec![], vec![]), temp_dir(name), 2, 2, input)
}

#[test]
fn a_send_change_changes_only_that_musicians_packets() {
    let changed = two_inputs("send-a");
    let reference = two_inputs("send-b");
    let mut streams = Vec::new();
    for rig in [&changed, &reference] {
        let ana = rig.engine.phone_audio("ana");
        let ben = rig.engine.phone_audio("ben");
        rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
        rig.ok(EngineCommand::PhoneJoined { musician_id: "ben".into() });
        rig.render(200);
        streams.push((ana, ben));
    }
    changed.ok(EngineCommand::SetMix { musician_id: "ana".into(), mix: mix(&[("in:1", 0.0), ("in:2", 6.0)], 0.0) });
    changed.render(150);
    reference.render(150);
    let [(a1, b1), (a2, b2)] = &mut streams[..] else { unreachable!() };
    let (ana_changed, ana_ref) = (packets(a1, 350), packets(a2, 350));
    let (ben_changed, ben_ref) = (packets(b1, 350), packets(b2, 350));
    for (k, ((h1, s1), (h2, s2))) in ben_changed.iter().zip(&ben_ref).enumerate() {
        assert!(h1.flags == h2.flags && h1.seq == h2.seq && s1 == s2, "ben's packet {k} changed");
    }
    assert!(ana_changed[..200].iter().zip(&ana_ref[..200]).all(|(a, b)| a.1 == b.1), "ana equal before the change");
    assert!(ana_changed[201..].iter().zip(&ana_ref[201..]).all(|(a, b)| a.1 != b.1), "ana's packets follow her new send");
    changed.shutdown();
    reference.shutdown();
}

#[test]
fn a_jump_splices_sample_exact_on_the_bar_with_a_5_ms_equal_power_crossfade() {
    let lib = temp_dir("jump");
    // 240 bpm 4/4: a bar is 48000 samples.
    let sections = [("a", SectionKind::Verse, 0, 48_000), ("b", SectionKind::Chorus, 48_000, 96_000), ("c", SectionKind::Bridge, 96_000, 144_000)];
    let s = song("jmp", 144_000, 240.0, &sections, vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |f, _| if f < 48_000 { 0.1 } else if f < 96_000 { 0.2 } else { 0.4 });
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "jmp");
    let mut out = rig.render(50);
    accepted(cue);
    accepted(play);
    let jump = rig.transport(jump_to("c", JumpAt::Bar));
    out.extend(rig.render(350));
    accepted(jump);
    let left = channel(&out, 2, 0);
    assert!(left[..48_000].iter().all(|x| (*x - 0.1).abs() < 1e-6), "section a until the bar line");
    for i in 0..240 {
        let p = i as f32 / 240.0 * std::f32::consts::FRAC_PI_2;
        let want = 0.2 * p.cos() + 0.4 * p.sin();
        assert!((left[48_000 + i] - want).abs() < 1e-5, "splice frame {i}: {} != {want}", left[48_000 + i]);
    }
    assert!(left[48_240..].iter().all(|x| (*x - 0.4).abs() < 1e-6), "section c after the 5 ms crossfade");
    rig.shutdown();
}

#[test]
fn markers_become_midi_cues_at_their_samples() {
    let lib = temp_dir("cues");
    let sections = [("a", SectionKind::Verse, 0, 48_000), ("b", SectionKind::Chorus, 48_000, 96_000)];
    let mut s = song("cue", 96_000, 240.0, &sections, vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    s.midi.program = Some(7);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    let st = state(patch(vec![], vec![], 0.0), &[]);
    let mut rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "cue");
    rig.render(400);
    accepted(cue);
    accepted(play);
    let stop = rig.transport(TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    rig.render(30);
    accepted(stop);
    let mut cues = Vec::new();
    while cues.len() < 4 {
        cues.push(wait_event(&mut rig.events, 5, |e| match e {
            EngineEvent::Cue { sample, cue } => Some((*sample, *cue)),
            _ => None,
        }));
    }
    assert_eq!(
        cues,
        vec![
            (0, Cue::SongStart { program: Some(7), setlist_index: None }),
            (0, Cue::SectionStart { index: 0, kind: SectionKind::Verse }),
            (48_000, Cue::SectionStart { index: 1, kind: SectionKind::Chorus }),
            // Stop now at sample 51200, after its 50 ms ramp.
            (53_600, Cue::Stop),
        ]
    );
    rig.shutdown();
}

/// A 10 s song whose tracks are constant (drums 0.1, click 0.1) over input 1: ana hears the input and both track
/// buses, ben only the click, cy only the input.
fn fade_rig(name: &str) -> Rig {
    let lib = temp_dir(name);
    let stems = vec![stem("drums", StemRole::Drums, Some("drums"), true, 2), stem("click", StemRole::Click, None, false, 1)];
    let s = song("fade", 480_000, 120.0, &[("all", SectionKind::Verse, 0, 480_000)], stems);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    write_stem(&lib, &s, "click", |_, _| 0.1);
    let tracks = mix(&[("in:1", 0.0), ("grp:drums", 0.0), ("click", 0.0)], 0.0);
    let st = state(
        patch(vec![input(1, false)], vec![], 0.0),
        &[
            ("ana", tracks, safety(-6.0, 500)),
            ("ben", mix(&[("click", 0.0)], 0.0), safety(-6.0, 500)),
            ("cy", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500)),
        ],
    );
    Rig::new(st, catalog(vec![s], vec![]), lib, 1, 1, Box::new(|f, _| sine(f, 375.0, 0.1)))
}

/// The next `n` blocks of three phone streams, read in step: (ana, ben, cy) levels.
fn three(streams: [&mut mpsc::Receiver<Bytes>; 3], n: usize) -> (f32, f32, f32) {
    let [ana, ben, cy] = streams;
    (level(&packets(ana, n)), level(&packets(ben, n)), level(&packets(cy, n)))
}

/// The next `n` blocks of one phone stream, its level.
fn stream_level(stream: &mut mpsc::Receiver<Bytes>, n: usize) -> f32 {
    level(&packets(stream, n))
}

#[test]
fn a_fade_out_silences_every_stem_over_three_seconds_and_leaves_the_live_channels_alone() {
    let rig = fade_rig("fade-out");
    let mut ana = rig.engine.phone_audio("ana");
    let mut ben = rig.engine.phone_audio("ben");
    let mut cy = rig.engine.phone_audio("cy");
    for id in ["ana", "ben", "cy"] {
        rig.ok(EngineCommand::PhoneJoined { musician_id: id.into() });
    }
    let (cue, play) = cue_and_play(&rig, "fade");
    rig.render(400); // 1 s: the join's fade-in is over
    accepted(cue);
    accepted(play);
    let _ = three([&mut ana, &mut ben, &mut cy], 400);
    rig.render(125);
    let (a0, b0, c0) = three([&mut ana, &mut ben, &mut cy], 125);
    assert!(a0 > b0 && b0 > 0.02 && c0 > 0.02, "the tracks and the input are audible: {a0} {b0} {c0}");

    let fade = rig.transport(TransportCmd::Stop(TransportStop { when: StopWhen::Fade, fade_ms: None }));
    // 2.4 - 2.7 s of the fade: the tracks are most of the way out, the live input is not touched
    rig.render(900);
    let _ = three([&mut ana, &mut ben, &mut cy], 900);
    rig.render(125);
    let (a1, b1, c1) = three([&mut ana, &mut ben, &mut cy], 125);
    assert!(a1 < 0.7 * a0, "the tracks fall: {a0} -> {a1}");
    assert!((c1 / c0 - 1.0).abs() < 0.05, "the live input keeps its level during the fade: {c0} -> {c1}");
    assert!(b1 < 0.4 * b0, "the click stem fades: {b0} -> {b1}");
    // past 3 s: every track stem is silent and only the live input is left, at its level
    rig.render(300);
    let _ = three([&mut ana, &mut ben, &mut cy], 300);
    rig.render(125);
    let (a2, b2, c2) = three([&mut ana, &mut ben, &mut cy], 125);
    assert!(b2 < 0.001, "the click stem is silent: {b2}");
    assert!((a2 / c2 - 1.0).abs() < 0.05, "only the live input is left: {a2} vs {c2}");
    assert!((c2 / c0 - 1.0).abs() < 0.05, "the live input keeps its level: {c0} -> {c2}");
    accepted(fade);
    // the song stopped as after stop now: the position is past the fade
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.engine.transport().state != TransportState::Stopped {
        assert!(Instant::now() < deadline, "the transport never stopped after the fade");
        std::thread::sleep(Duration::from_millis(10));
    }
    rig.shutdown();
}

#[test]
fn the_engine_reports_the_fade_while_it_lasts_and_answers_busy_until_it_is_over() {
    let rig = fade_rig("fade-pending");
    let (cue, play) = cue_and_play(&rig, "fade");
    rig.render(40);
    accepted(cue);
    accepted(play);
    let fade = rig.transport(TransportCmd::Stop(TransportStop { when: StopWhen::Fade, fade_ms: None }));
    // the desk and the phones hear about it on the next transport push
    let mut n = 0;
    while !matches!(rig.engine.transport().pending, Some(Pending::FadeOut { by: Some(ref by), .. }) if by == "test") {
        assert!(n < 400, "the engine never reported the fade");
        rig.render(1);
        n += 1;
    }
    accepted(fade);
    assert_eq!(rig.engine.transport().state, TransportState::Playing, "the mode keeps while the tracks fade");
    let jump = rig.transport(jump_to("all", JumpAt::Now));
    rig.render(2);
    assert_eq!(jump.blocking_recv().expect("the engine answers").unwrap_err().code, ErrorCode::Busy);
    rig.render(1200); // past the 3 s
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.engine.transport().state != TransportState::Stopped {
        assert!(Instant::now() < deadline, "the transport never stopped after the fade");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(rig.engine.transport().pending, None);
    rig.shutdown();
}

#[test]
fn a_fade_of_its_own_length_ends_in_the_mirror_when_the_audio_silences() {
    let rig = fade_rig("fade-own-length");
    let mut ben = rig.engine.phone_audio("ben");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ben".into() });
    let (cue, play) = cue_and_play(&rig, "fade");
    rig.render(400);
    accepted(cue);
    accepted(play);
    let _ = stream_level(&mut ben, 400);
    rig.render(125);
    assert!(stream_level(&mut ben, 125) > 0.02, "the click is audible");

    // 1 s of fade: the mirror reports that length, and the audio is still there half way and silent at its end
    let fade = rig.transport(TransportCmd::Stop(TransportStop { when: StopWhen::Fade, fade_ms: Some(1000) }));
    let mut n = 0;
    let ms_left = loop {
        match rig.engine.transport().pending {
            Some(Pending::FadeOut { ms_left, .. }) => break ms_left,
            _ => {
                assert!(n < 400, "the engine never reported the fade");
                rig.render(1);
                n += 1;
            }
        }
    };
    assert!(ms_left <= 1000, "the mirror carries the fade's own length, not the show's: {ms_left}");
    accepted(fade);
    let _ = stream_level(&mut ben, n);
    rig.render(180); // about half of the fade
    let _ = stream_level(&mut ben, 180);
    rig.render(25);
    assert!(stream_level(&mut ben, 25) > 0.001, "half way through the fade the click still plays");
    rig.render(190); // past its end and the 50 ms ramp after it
    let _ = stream_level(&mut ben, 190);
    rig.render(25);
    assert!(stream_level(&mut ben, 25) < 0.001, "silent at the fade's own end");
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.engine.transport().state != TransportState::Stopped {
        assert!(Instant::now() < deadline, "the mirror never stopped");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(rig.engine.transport().pending, None);
    rig.shutdown();
}

#[test]
fn a_lost_device_sends_silence_stops_the_transport_and_comes_back_through_safe_start() {
    let lib = temp_dir("lost");
    let s = song("long", 480_000, 120.0, &[("all", SectionKind::Verse, 0, 480_000)], vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    let outputs = vec![output(1, true, OutputKind::House, "grp:drums"), output(3, false, OutputKind::Monitor, "mix:ana")];
    let p = patch(vec![input(1, false)], outputs, 8.0);
    let st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500))]);
    let mut rig = Rig::new(st, catalog(vec![s], vec![]), lib, 1, 3, Box::new(|f, _| sine(f, 375.0, 0.1)));
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let (cue, play) = cue_and_play(&rig, "long");
    let out = rig.render(300);
    accepted(cue);
    accepted(play);
    let steady = level(&packets(&mut ana, 300)[290..]);
    let monitor_steady = block_rms(&channel(&out, 3, 2), 299);

    rig.driver.lose_device();
    let status = wait_event(&mut rig.events, 5, |e| match e {
        EngineEvent::Device { status, .. } => Some(status.clone()),
        _ => None,
    });
    assert_eq!((status.ok, status.reason), (false, Some(DeviceErrorReason::Lost)));
    assert_eq!(rig.engine.device(), status);
    let deadline = Instant::now() + Duration::from_secs(5);
    while rig.engine.transport().state != TransportState::Stopped {
        assert!(Instant::now() < deadline, "the transport stops after a device loss");
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut silent = 0;
    let deadline = Instant::now() + Duration::from_secs(5);
    while silent < 20 {
        assert!(Instant::now() < deadline, "silence packets while the device is lost");
        if let Ok(b) = ana.try_recv() {
            let (h, _) = decode(&b);
            if h.flags & FLAG_SILENCE != 0 && b.len() == 16 {
                silent += 1;
            }
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    rig.driver.restore_device();
    let back = wait_event(&mut rig.events, 6, |e| match e {
        EngineEvent::Device { status, info } if status.ok => Some(info.clone()),
        _ => None,
    });
    assert_eq!(back.map(|i| i.sample_rate), Some(48_000));
    let out = rig.render(8);
    let monitor = channel(&out, 3, 2);
    let monitor_start = db(rms(&monitor[2 * BLOCK..4 * BLOCK]) / monitor_steady);
    assert!((-21.5..=-18.5).contains(&monitor_start), "the monitor comes back through safe start too: {monitor_start:.2} dB");
    // Skip the outage's silence packets still queued for this phone; the first live packet follows them.
    let mut p = Vec::new();
    while p.len() < 8 {
        let next = packets(&mut ana, 1).remove(0);
        if p.is_empty() && next.0.flags & FLAG_SILENCE != 0 {
            continue;
        }
        p.push(next);
    }
    assert!(p[0].0.flags & FLAG_DISCONTINUITY != 0, "the first packet after the restart resyncs the phone");
    let start = db(level(&p[2..4]) / steady);
    assert!((-21.5..=-18.5).contains(&start), "back through safe start: {start:.2} dB");
    rig.shutdown();
}

#[test]
fn saved_effect_sends_feed_the_effects_after_a_restart() {
    // Input 1 into the reverb, the reverb return on house output 1; without a saved send the return stays silent.
    for (saved, audible) in [(Some(0.0), true), (None, false)] {
        let p = patch(vec![input(1, false)], vec![output(1, false, OutputKind::House, "fx:reverb")], 0.0);
        let mut st = state(p, &[]);
        if let Some(db) = saved {
            st.fx_sends.insert(1, FxSends { reverb: Some(db), delay: None });
        }
        let rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("fxsend"), 1, 1, Box::new(|f, _| sine(f, 440.0, 0.5)));
        let out = rig.render(400);
        assert_eq!(peak(&out) > 0.0, audible, "saved send {saved:?}: reverb return peak {}", peak(&out));
        rig.shutdown();
    }
}

fn block_rms(x: &[f32], k: usize) -> f32 {
    rms(&x[k * BLOCK..(k + 1) * BLOCK])
}

/// The lowest level of any block of `x` against `full`, dB.
fn dip(x: &[f32], full: f32) -> f32 {
    (0..x.len() / BLOCK).map(|k| db(block_rms(x, k) / full)).fold(0.0f32, f32::min)
}

fn set_outputs(rig: &Rig, outputs: Vec<PatchOutput>) {
    rig.ok(EngineCommand::SetPatch(ValidPatch::for_tests(patch(vec![input(1, false)], outputs, 8.0))));
}

#[test]
fn a_monitor_output_starts_at_the_safe_start_each_time_it_is_patched_and_the_other_outputs_keep_their_level() {
    // A drummer on a wired monitor (mix:dan) who never opens a phone, from the saved patch; then Eve's monitor is
    // patched while the engine runs; then dan's is removed and patched again (ROUTING 2, CORE-API 8 and 11
    // 2026-11-27; review 13, finding 2).
    let dan_only = vec![output(1, false, OutputKind::Monitor, "mix:dan")];
    let m = mix(&[("in:1", 0.0)], 0.0);
    let st = state(patch(vec![input(1, false)], dan_only.clone(), 8.0), &[("dan", m.clone(), safety(-6.0, 500)), ("eve", m, safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("monitor"), 1, 2, Box::new(|f, _| sine(f, 375.0, 0.1)));
    let dan = channel(&rig.render(400), 2, 0);
    let dan_full = block_rms(&dan, 399);
    assert!(dan_full > 0.02, "dan's monitor carries his mix: {dan_full}");
    let start = db(block_rms(&dan, 2) / dan_full);
    assert!((-21.0..=-19.0).contains(&start), "dan's monitor starts at the safe start: {start:.2} dB");

    let mut both = dan_only;
    both.push(output(2, false, OutputKind::Monitor, "mix:eve"));
    set_outputs(&rig, both.clone());
    let out = rig.render(400);
    let eve = channel(&out, 2, 1);
    let eve_full = block_rms(&eve, 399);
    assert!(eve_full > 0.02, "eve's new monitor carries her mix: {eve_full}");
    let start = db(block_rms(&eve, 2) / eve_full);
    assert!((-21.0..=-19.0).contains(&start), "eve's monitor starts at the safe start: {start:.2} dB");
    let d = dip(&channel(&out, 2, 0), dan_full);
    assert!(d > -0.5, "dan's monitor keeps its level when eve's is patched: it dips to {d:.2} dB");

    // The same patch sent again changes nothing.
    set_outputs(&rig, both.clone());
    let out = rig.render(50);
    for (name, ch, full) in [("dan", 0, dan_full), ("eve", 1, eve_full)] {
        let d = dip(&channel(&out, 2, ch), full);
        assert!(d > -0.5, "{name}'s monitor keeps its level when the same patch comes again: it dips to {d:.2} dB");
    }

    // Dan's output removed, then patched again: it starts at the safe start and fades in, as at its first patch.
    set_outputs(&rig, vec![output(2, false, OutputKind::Monitor, "mix:eve")]);
    let out = rig.render(50);
    assert!(channel(&out, 2, 0).iter().all(|x| *x == 0.0), "dan's removed output is silent");
    let mut eve = channel(&out, 2, 1);
    set_outputs(&rig, both);
    let out = rig.render(250);
    let dan = channel(&out, 2, 0);
    let start = db(block_rms(&dan, 2) / dan_full);
    assert!((-21.0..=-19.0).contains(&start), "dan's monitor patched again starts at the safe start: {start:.2} dB");
    let end = db(block_rms(&dan, 249) / dan_full);
    assert!(end.abs() < 0.5, "and fades in: {end:.2} dB");
    eve.extend(channel(&out, 2, 1));
    let d = dip(&eve, eve_full);
    assert!(d > -0.5, "eve's monitor keeps its level while dan's is removed and patched again: it dips to {d:.2} dB");
    rig.shutdown();
}

/// Dan's mix (input 1, a 375 Hz sine) with these outputs, on a device of 1 x 2 channels.
fn wired(name: &str, outputs: Vec<PatchOutput>) -> Rig {
    let p = patch(vec![input(1, false)], outputs, 8.0);
    let st = state(p, &[("dan", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500))]);
    Rig::new(st, catalog(vec![], vec![]), temp_dir(name), 1, 2, Box::new(|f, _| sine(f, 375.0, 0.1)))
}

#[test]
fn a_phone_joining_a_mix_already_on_a_monitor_ramps_only_its_own_stream() {
    // Safe start is per listener path (CORE-API 8 and 11, 2026-11-27): the wired monitor already playing dan's mix
    // keeps its level while his phone starts 20 dB down and fades in.
    let rig = wired("join-per-path", vec![output(1, false, OutputKind::Monitor, "mix:dan")]);
    let full = block_rms(&channel(&rig.render(400), 2, 0), 399);
    let mut phone = rig.engine.phone_audio("dan");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "dan".into() });
    let monitor = channel(&rig.render(250), 2, 0);
    let dip = (0..250).map(|k| db(block_rms(&monitor, k) / full)).fold(0.0f32, f32::min);
    assert!(dip > -0.5, "the monitor keeps its level when the phone joins: it dips to {dip:.2} dB");
    let p = packets(&mut phone, 250);
    let start = db(level(&p[2..4]) / full);
    assert!((-21.0..=-19.0).contains(&start), "the phone starts at the safe start: {start:.2} dB");
    let end = db(level(&p[240..]) / full);
    assert!(end.abs() < 0.5, "and fades in to the mix's level: {end:.2} dB");
    rig.shutdown();
}

#[test]
fn a_monitor_patched_while_the_phone_plays_starts_at_the_safe_start_and_the_phone_keeps_its_level() {
    let rig = wired("patch-per-path", vec![]);
    let mut phone = rig.engine.phone_audio("dan");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "dan".into() });
    rig.render(400);
    let full = level(&packets(&mut phone, 400)[390..]);
    let monitor = vec![output(1, false, OutputKind::Monitor, "mix:dan")];
    rig.ok(EngineCommand::SetPatch(ValidPatch::for_tests(patch(vec![input(1, false)], monitor, 8.0))));
    let out = channel(&rig.render(250), 2, 0);
    let start = db(block_rms(&out, 2) / full);
    assert!((-21.0..=-19.0).contains(&start), "the new monitor starts at the safe start: {start:.2} dB");
    let end = db(block_rms(&out, 249) / full);
    assert!(end.abs() < 0.5, "and fades in: {end:.2} dB");
    let dip = packets(&mut phone, 250).iter().map(|(_, s)| db(rms(s) / full)).fold(0.0f32, f32::min);
    assert!(dip > -0.5, "the phone keeps its level: it dips to {dip:.2} dB");
    rig.shutdown();
}

#[test]
fn a_monitor_output_pointed_at_another_musicians_mix_starts_at_the_safe_start_and_the_other_output_keeps_its_level() {
    // Ana on output 1, Ben on output 2 (CORE-API 8 and 11, 2026-11-27).
    let rig = two_ears("repoint", 0.2, 500);
    let out = rig.render(300);
    let full = [block_rms(&channel(&out, 3, 0), 299), block_rms(&channel(&out, 3, 1), 299)];
    assert!(full[0] > 0.05 && full[1] > 0.05, "both monitors carry their mixes: {full:?}");

    // Output 1 to Ben's mix, which already plays on output 2.
    let both_ben = vec![output(1, false, OutputKind::Monitor, "mix:ben"), output(2, false, OutputKind::Monitor, "mix:ben")];
    rig.ok(EngineCommand::SetPatch(ValidPatch::for_tests(patch(vec![input(1, false)], both_ben, 8.0))));
    let out = rig.render(250);
    let one = channel(&out, 3, 0);
    let start = db(block_rms(&one, 2) / full[1]);
    assert!((-21.0..=-19.0).contains(&start), "output 1 on ben's mix starts at the safe start: {start:.2} dB");
    let end = db(block_rms(&one, 249) / full[1]);
    assert!(end.abs() < 0.5, "and fades in: {end:.2} dB");
    let d = dip(&channel(&out, 3, 1), full[1]);
    assert!(d > -0.5, "output 2 keeps ben's mix at its level: it dips to {d:.2} dB");

    // Output 2 to Ana's mix, which is on no output now.
    let swapped = vec![output(1, false, OutputKind::Monitor, "mix:ben"), output(2, false, OutputKind::Monitor, "mix:ana")];
    rig.ok(EngineCommand::SetPatch(ValidPatch::for_tests(patch(vec![input(1, false)], swapped, 8.0))));
    let out = rig.render(250);
    let two = channel(&out, 3, 1);
    let start = db(block_rms(&two, 2) / full[0]);
    assert!((-21.0..=-19.0).contains(&start), "output 2 on ana's mix starts at the safe start: {start:.2} dB");
    let end = db(block_rms(&two, 249) / full[0]);
    assert!(end.abs() < 0.5, "and fades in: {end:.2} dB");
    let d = dip(&channel(&out, 3, 0), full[1]);
    assert!(d > -0.5, "output 1 keeps ben's mix at its level: it dips to {d:.2} dB");
    rig.shutdown();
}

#[test]
fn a_monitor_output_patched_while_ears_are_faded_stays_silent_until_unfade_then_starts_at_the_safe_start() {
    let dan = || vec![output(1, false, OutputKind::Monitor, "mix:dan")];
    let rig = wired("patch-faded", dan());
    let full = block_rms(&channel(&rig.render(400), 2, 0), 399);
    rig.ok(EngineCommand::FadeAllEars);
    rig.render(400);

    // While faded: dan's output removed, patched again, then a second output on his mix.
    set_outputs(&rig, vec![]);
    rig.render(10);
    set_outputs(&rig, dan());
    let mut out = rig.render(10);
    let mut two = dan();
    two.push(output(2, false, OutputKind::Monitor, "mix:dan"));
    set_outputs(&rig, two);
    out.extend(rig.render(375));
    assert!(out.iter().all(|x| *x == 0.0), "every output patched while ears are faded stays silent");

    rig.ok(EngineCommand::UnfadeAllEars);
    let out = rig.render(250);
    for ch in 0..2 {
        let side = channel(&out, 2, ch);
        let start = db(block_rms(&side, 2) / full);
        assert!((-21.5..=-18.5).contains(&start), "output {} comes back through safe start: {start:.2} dB", ch + 1);
        let end = db(block_rms(&side, 249) / full);
        assert!(end.abs() < 0.5, "output {} fades in: {end:.2} dB", ch + 1);
    }
    rig.shutdown();
}

#[test]
fn a_shorter_fade_in_set_during_a_fade_in_rises_on_from_the_level_reached() {
    // Safe start -20 dB and a 10 s fade-in; 4 s in (-12 dB) the engineer sets 500 ms (CORE-API 8; review 13,
    // finding 3).
    let p = patch(vec![input(1, false)], vec![], 8.0);
    let st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 10_000))]);
    let rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("fade-set"), 1, 1, Box::new(|f, _| sine(f, 375.0, 0.1)));
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.render(1500);
    rig.ok(EngineCommand::SetSafety { musician_id: "ana".into(), safety: safety(-6.0, 500) });
    rig.render(400);
    let levels: Vec<f32> = packets(&mut ana, 1900).iter().map(|(_, s)| rms(s)).collect();
    let full = levels[1860..].iter().sum::<f32>() / 40.0;
    let at = |k: usize| db(levels[k] / full);
    assert!((-12.5..=-11.5).contains(&at(1499)), "4 s into the 10 s fade-in: {:.2} dB", at(1499));
    assert!((at(1501) - at(1499)).abs() < 0.5, "no jump when the fade-in gets shorter: {:.2} -> {:.2} dB", at(1499), at(1501));
    assert!(levels[1499..1700].windows(2).all(|w| w[1] >= w[0] * 0.999), "it only rises");
    assert!(at(1690).abs() < 0.1, "500 ms later at full level: {:.2} dB", at(1690));
    rig.shutdown();
}

#[test]
fn a_shorter_fade_in_set_during_an_outputs_own_fade_in_rises_on_from_the_level_reached() {
    // Dan's mix on output 1; output 2 patched to it with a 10 s fade-in; 4 s in (-12 dB) the engineer sets 500 ms
    // (CORE-API 8 and 11, 2026-11-27).
    let dan = || vec![output(1, false, OutputKind::Monitor, "mix:dan")];
    let rig = wired("ramp-set", dan());
    let full = block_rms(&channel(&rig.render(400), 2, 0), 399);
    rig.ok(EngineCommand::SetSafety { musician_id: "dan".into(), safety: safety(-6.0, 10_000) });
    let mut two = dan();
    two.push(output(2, false, OutputKind::Monitor, "mix:dan"));
    set_outputs(&rig, two);
    let mut out = rig.render(1500);
    rig.ok(EngineCommand::SetSafety { musician_id: "dan".into(), safety: safety(-6.0, 500) });
    out.extend(rig.render(400));
    let side = channel(&out, 2, 1);
    let levels: Vec<f32> = (0..1900).map(|k| block_rms(&side, k)).collect();
    let at = |k: usize| db(levels[k] / full);
    assert!((-12.5..=-11.5).contains(&at(1499)), "4 s into the 10 s fade-in: {:.2} dB", at(1499));
    assert!((at(1501) - at(1499)).abs() < 0.5, "no jump when the fade-in gets shorter: {:.2} -> {:.2} dB", at(1499), at(1501));
    assert!(levels[1499..1700].windows(2).all(|w| w[1] >= w[0] * 0.999), "it only rises");
    assert!(at(1690).abs() < 0.1, "500 ms later at full level: {:.2} dB", at(1690));
    let d = dip(&channel(&out, 2, 0), full);
    assert!(d > -0.5, "output 1 keeps its level: it dips to {d:.2} dB");
    rig.shutdown();
}

#[test]
fn a_device_restart_during_an_outputs_own_fade_in_brings_it_back_through_safe_start() {
    // Output 2 patched to dan's mix (already on output 1) with a 4 s fade-in; the device is lost and comes back
    // 100 blocks in (CORE-API 8: after a device restart every monitor output goes through safe start and fade-in).
    let dan = || vec![output(1, false, OutputKind::Monitor, "mix:dan")];
    let mut rig = wired("ramp-restart", dan());
    let full = block_rms(&channel(&rig.render(400), 2, 0), 399);
    rig.ok(EngineCommand::SetSafety { musician_id: "dan".into(), safety: safety(-6.0, 4000) });
    let mut two = dan();
    two.push(output(2, false, OutputKind::Monitor, "mix:dan"));
    set_outputs(&rig, two);
    rig.render(100);
    rig.driver.lose_device();
    wait_event(&mut rig.events, 5, |e| matches!(e, EngineEvent::Device { status, .. } if !status.ok).then_some(()));
    rig.driver.restore_device();
    wait_event(&mut rig.events, 6, |e| matches!(e, EngineEvent::Device { status, .. } if status.ok).then_some(()));
    let out = rig.render(8);
    for ch in 0..2 {
        let side = channel(&out, 2, ch);
        let start = db(rms(&side[2 * BLOCK..4 * BLOCK]) / full);
        assert!((-21.5..=-18.5).contains(&start), "output {} comes back through safe start: {start:.2} dB", ch + 1);
    }
    rig.shutdown();
}

#[test]
fn saving_the_playing_song_never_drops_out_and_the_change_plays_from_the_next_play() {
    // The engineer lowers a stem during soundcheck playback: song.save, so a new catalog with that song changed
    // (CORE-API 2 "playback never stops"; review 13, finding 4).
    let lib = temp_dir("save-playing");
    let s = song("long", 480_000, 120.0, &[("all", SectionKind::Verse, 0, 480_000)], vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s.clone()], vec![]), lib, 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "long");
    rig.render(300);
    accepted(cue);
    accepted(play);
    let mut saved = s;
    saved.stems[0].default_db = -6.0;
    rig.ok(EngineCommand::SetCatalog(catalog(vec![saved], vec![])));
    let during = channel(&rig.render(200), 2, 0);
    let worst = during.iter().fold(1.0f32, |m, x| m.min(x.abs()));
    assert!(during.iter().all(|x| (*x - 0.1).abs() < 1e-6), "the playing song plays on as it was (lowest sample {worst})");

    let stop = rig.transport(TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    rig.render(100);
    accepted(stop);
    let (cue, play) = cue_and_play(&rig, "long");
    let again = channel(&rig.render(100), 2, 0);
    accepted(cue);
    accepted(play);
    let want = 0.1 * 10f32.powf(-6.0 / 20.0);
    assert!(again[1000..].iter().all(|x| (*x - want).abs() < 1e-4), "the saved change plays from the next play: {}", again[1000]);
    rig.shutdown();
}

/// `write_stem` with `extra` frames more, as a re-import brings a corrected take in under the same stem file name: the
/// file's size and its modified time both change.
fn reimport_stem(library: &std::path::Path, song: &Song, stem_id: &str, amp: f32, extra: usize) {
    let stem = song.stems.iter().find(|s| s.id == stem_id).unwrap();
    let dir = library.join("songs").join(&song.id).join("stems");
    std::fs::create_dir_all(&dir).unwrap();
    let spec = hound::WavSpec {
        channels: stem.channels as u16,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(dir.join(&stem.file), spec).unwrap();
    for _ in 0..song.length_samples as usize + extra {
        for _ in 0..stem.channels as usize {
            w.write_sample(amp).unwrap();
        }
    }
    w.finalize().unwrap();
}

#[test]
fn a_reimported_song_plays_its_new_stem_audio_from_the_next_play() {
    // A re-import brings a corrected take in under the same stem file names and the same song.json: the pages and the
    // open files behind them are the old take, so the song that plays keeps the audio it started with, and the next
    // play is the new take (CORE-API 11; review wave 1, finding 1). A level-only save reloads nothing at all.
    let lib = temp_dir("reimport");
    let s = song("ri", 96_000, 120.0, &[], vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s.clone()], vec![]), lib.clone(), 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "ri");
    rig.render(300);
    accepted(cue);
    accepted(play);
    let first = channel(&rig.render(20), 2, 0);
    assert!(first.iter().all(|x| (*x - 0.1).abs() < 1e-6), "the first take plays: {}", first[10]);

    // A save that changes a level only leaves the pages and the open files alone: nothing is loaded again.
    let mut quieter = s.clone();
    quieter.stems[0].default_db = -6.0;
    rig.ok(EngineCommand::SetCatalog(catalog(vec![quieter], vec![])));
    let held = channel(&rig.render(60), 2, 0);
    assert!(held.iter().all(|x| (*x - 0.1).abs() < 1e-6), "a level-only save reloads nothing: {}", held[10]);

    // The engineer fixes the take and saves the song again: the song that plays keeps its old audio.
    reimport_stem(&lib, &s, "drums", 0.3, 4_800);
    rig.ok(EngineCommand::SetCatalog(catalog(vec![s.clone()], vec![])));
    let during = channel(&rig.render(40), 2, 0);
    assert!(during.iter().all(|x| (*x - 0.1).abs() < 1e-6), "the song that plays keeps its take: {}", during[10]);

    let stop = rig.transport(TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    rig.render(100);
    accepted(stop);
    let (cue, play) = cue_and_play(&rig, "ri");
    let again = channel(&rig.render(100), 2, 0);
    accepted(cue);
    accepted(play);
    let last = again[2000];
    assert!(again[2000..].iter().all(|x| (*x - 0.3).abs() < 1e-6), "the new take plays from the next play: {last}");
    rig.shutdown();
}

#[test]
fn a_house_delay_change_during_its_crossfade_never_clicks() {
    // A slider drag: 0 -> 5 ms, then 10 ms while the first 20 ms crossfade still runs (ROUTING 3; review 13,
    // finding 5). A 100 Hz sine: the 5 ms tap is in opposite phase to the 0 and 10 ms taps.
    let lib = temp_dir("delay-drag");
    let s = song("sine", 96_000, 120.0, &[], vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |f, _| sine(f, 100.0, 0.5));
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "sine");
    let mut out = rig.render(43);
    accepted(cue);
    accepted(play);
    rig.ok(EngineCommand::SetHouseDelay { ms: 5.0 });
    out.extend(rig.render(3));
    rig.ok(EngineCommand::SetHouseDelay { ms: 10.0 });
    out.extend(rig.render(40));
    let left = channel(&out, 2, 0);
    // The sine moves at most 0.0066 per sample; a crossfade between two of its taps adds about 0.001.
    let step = left.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(step < 0.02, "the house output steps by {step}");
    let end = left.len();
    assert!(
        (end - 1000..end).all(|n| (left[n] - sine(n - 480, 100.0, 0.5)).abs() < 1e-4),
        "it ends on the 10 ms tap"
    );
    rig.shutdown();
}

#[test]
fn a_device_that_does_not_stop_is_marked_lost_and_the_engine_keeps_answering() {
    // An ASIO stop() that hangs: the audio core does not come back from the old callback within 10 s
    // (review 13, finding 8).
    let p = patch(vec![input(1, false)], vec![], 8.0);
    let st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500))]);
    let mut rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("hang"), 1, 1, no_input());
    rig.render(10);
    rig.driver.hang_stop();
    let reply = rig.send(EngineCommand::SelectDevice(device())).blocking_recv().expect("the engine answers device.select");
    let err = reply.expect_err("no device can open while the old callback holds the audio core");
    assert_eq!((err.code, err.reason), (ErrorCode::DeviceError, Some(DeviceErrorReason::Lost)), "{}", err.message);
    let status = rig.engine.device();
    assert_eq!((status.ok, status.reason), (false, Some(DeviceErrorReason::Lost)));
    wait_event(&mut rig.events, 5, |e| match e {
        EngineEvent::Alert(a) if a.level == AlertLevel::Danger && a.text.contains("did not stop") => Some(()),
        _ => None,
    });
    rig.ok(EngineCommand::SetMix { musician_id: "ana".into(), mix: mix(&[("in:1", -6.0)], 0.0) });

    // The driver lets go late: the engine's 2 s retry opens the device again.
    rig.driver.release_stop();
    wait_event(&mut rig.events, 6, |e| match e {
        EngineEvent::Device { status, .. } if status.ok => Some(()),
        _ => None,
    });
    rig.render(10);
    rig.shutdown();
}

#[test]
fn a_chosen_device_that_does_not_open_while_another_runs_is_dropped_and_the_engine_goes_back_through_safe_start() {
    // CORE-API 11 (2026-11-27): the device the engine runs or retries is always the one the saved state names.
    let p = patch(vec![input(1, false)], vec![], 8.0);
    let st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("fallback"), 1, 1, Box::new(|f, _| sine(f, 375.0, 0.1)));
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.render(300);
    let steady = level(&packets(&mut ana, 300)[290..]);

    rig.driver.refuse("Missing");
    let missing = Device { input_name: "Missing".into(), output_name: "Missing".into(), ..device() };
    let reply = rig.send(EngineCommand::SelectDevice(missing)).blocking_recv().expect("the engine answers device.select");
    let err = reply.expect_err("the new device does not open");
    assert_eq!((err.code, err.reason), (ErrorCode::DeviceError, Some(DeviceErrorReason::OpenFailed)), "{}", err.message);
    assert_eq!(rig.engine.device(), running_status(), "the device in force runs again");
    assert_eq!(rig.engine.selected_device(), Some(device()), "and it is the device the engine keeps");
    rig.render(8);
    // Skip silence packets sent while no device ran; the first live packet follows them.
    let mut p = Vec::new();
    while p.len() < 8 {
        let next = packets(&mut ana, 1).remove(0);
        if p.is_empty() && next.0.flags & FLAG_SILENCE != 0 {
            continue;
        }
        p.push(next);
    }
    let start = db(level(&p[2..4]) / steady);
    assert!((-21.5..=-18.5).contains(&start), "back on the device in force through safe start: {start:.2} dB");

    // The dropped device is not retried: past the 2 s retry the device in force still runs.
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(rig.engine.device(), running_status());
    assert_eq!(rig.engine.selected_device(), Some(device()));
    rig.render(8);
    rig.shutdown();
}

#[test]
fn a_device_whose_check_fails_is_never_started_and_the_engine_retries_it() {
    // CORE-API 11, 2026-11-30 device check: the check runs before the device is started, so a check that fails is a
    // device that does not open, and the 2 s retry tries it again.
    let p = patch(vec![input(1, false)], vec![], 8.0);
    let st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500))]);
    let mut rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("probe-fail"), 1, 1, Box::new(|f, _| sine(f, 375.0, 0.1)));
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.render(300);
    let steady = level(&packets(&mut ana, 300)[290..]);
    let starts = rig.driver.starts();

    rig.driver.fail_probe("Null");
    let reply = rig.send(EngineCommand::SelectDevice(device())).blocking_recv().expect("the engine answers device.select");
    let err = reply.expect_err("the device's check fails");
    assert_eq!((err.code, err.reason), (ErrorCode::DeviceError, Some(DeviceErrorReason::OpenFailed)), "{}", err.message);
    assert_eq!((rig.engine.device().ok, rig.engine.device().reason), (false, Some(DeviceErrorReason::OpenFailed)));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default())).blocking_recv().expect("the engine answers play");
    let err = play.expect_err("nothing plays without a device");
    assert_eq!((err.code, err.reason), (ErrorCode::DeviceError, Some(DeviceErrorReason::OpenFailed)), "{}", err.message);

    // The 2 s retry fails its check too, and never starts the device.
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(rig.driver.starts(), starts, "a failed check never calls start");
    assert_eq!((rig.engine.device().ok, rig.engine.device().reason), (false, Some(DeviceErrorReason::OpenFailed)));

    rig.driver.pass_probe();
    wait_event(&mut rig.events, 6, |e| match e {
        EngineEvent::Device { status, .. } if status.ok => Some(()),
        _ => None,
    });
    rig.render(8);
    // Skip silence packets sent while no device ran; the first live packet follows them.
    let mut p = Vec::new();
    while p.len() < 8 {
        let next = packets(&mut ana, 1).remove(0);
        if p.is_empty() && next.0.flags & FLAG_SILENCE != 0 {
            continue;
        }
        p.push(next);
    }
    let start = db(level(&p[2..4]) / steady);
    assert!((-21.5..=-18.5).contains(&start), "back through safe start: {start:.2} dB");
    rig.shutdown();
}

#[test]
fn a_listing_that_fails_keeps_the_last_device_list_and_says_why() {
    // CORE-API 11, 2026-11-30 device check: a driver that stops answering while the devices are listed must not turn
    // the desk's list into an empty one.
    let p = patch(vec![input(1, false)], vec![], 8.0);
    let st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500))]);
    let mut rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("devices-fail"), 1, 1, Box::new(|f, _| sine(f, 375.0, 0.1)));
    rig.render(4);
    let listed = rig.engine.devices().expect("the null driver lists its device");
    assert_eq!(listed.len(), 1);

    rig.driver.fail_devices();
    rig.driver.lose_device();
    rig.engine.flush();
    let alert = wait_event(&mut rig.events, 6, |e| match e {
        EngineEvent::Alert(a) if a.level == AlertLevel::Warn => Some(a.text.clone()),
        _ => None,
    });
    assert!(alert.starts_with("the audio devices could not be listed: "), "{alert}");
    assert_eq!(rig.engine.devices().expect("the last list is kept"), listed);
    rig.shutdown();
}

#[test]
fn a_chosen_device_whose_check_fails_while_another_runs_goes_back_to_the_device_in_force() {
    let p = patch(vec![input(1, false)], vec![], 8.0);
    let st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("probe-fallback"), 1, 1, Box::new(|f, _| sine(f, 375.0, 0.1)));
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.render(300);
    let steady = level(&packets(&mut ana, 300)[290..]);

    rig.driver.fail_probe("Missing");
    let missing = Device { input_name: "Missing".into(), output_name: "Missing".into(), ..device() };
    let starts = rig.driver.starts();
    let reply = rig.send(EngineCommand::SelectDevice(missing)).blocking_recv().expect("the engine answers device.select");
    let err = reply.expect_err("the new device's check fails");
    assert_eq!((err.code, err.reason), (ErrorCode::DeviceError, Some(DeviceErrorReason::OpenFailed)), "{}", err.message);
    assert_eq!(rig.engine.device(), running_status(), "the device in force runs again");
    assert_eq!(rig.engine.selected_device(), Some(device()));
    // Only the device in force was started: the one whose check failed never reached start.
    assert_eq!(rig.driver.starts(), starts + 1, "the device in force is the only one started");
    rig.render(8);
    let mut p = Vec::new();
    while p.len() < 8 {
        let next = packets(&mut ana, 1).remove(0);
        if p.is_empty() && next.0.flags & FLAG_SILENCE != 0 {
            continue;
        }
        p.push(next);
    }
    let start = db(level(&p[2..4]) / steady);
    assert!((-21.5..=-18.5).contains(&start), "back on the device in force through safe start: {start:.2} dB");
    rig.shutdown();
}

#[test]
fn choosing_the_same_device_again_reopens_it_and_every_listener_comes_back_through_safe_start() {
    // A FlexASIO exclusive-mode change reaches the engine as a device.select of the SAME name (CORE-API 11, 2026-11-27
    // wave 2): the device is closed and reopened, and a reopen goes through safe start (section 8).
    let p = patch(vec![input(1, false)], vec![], 8.0);
    let st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("exclusive-reopen"), 1, 1, Box::new(|f, _| sine(f, 375.0, 0.1)));
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.render(300);
    let steady = level(&packets(&mut ana, 300)[290..]);

    let reopened = Device { exclusive: Some(true), ..device() };
    let reply = rig.send(EngineCommand::SelectDevice(reopened.clone())).blocking_recv().expect("the engine answers device.select");
    reply.expect("the same device opens again");
    assert_eq!(rig.engine.selected_device(), Some(reopened), "the engine runs the device the desk chose");
    rig.render(8);
    // Skip silence packets sent while no device ran; the first live packet follows them.
    let mut p = Vec::new();
    while p.len() < 8 {
        let next = packets(&mut ana, 1).remove(0);
        if p.is_empty() && next.0.flags & FLAG_SILENCE != 0 {
            continue;
        }
        p.push(next);
    }
    let start = db(level(&p[2..4]) / steady);
    assert!((-21.5..=-18.5).contains(&start), "the reopened device ramps from the safe start: {start:.2} dB");
    rig.shutdown();
}

/// A song with drums (0.1), bass (0.2) and a click (0.25) stem, all constant, in groups `drums` and `bass`.
fn house_song(name: &str) -> (std::path::PathBuf, Song) {
    let lib = temp_dir(name);
    let stems = vec![
        stem("click", StemRole::Click, None, false, 2),
        stem("drums", StemRole::Drums, Some("drums"), true, 2),
        stem("bass", StemRole::Bass, Some("bass"), true, 2),
    ];
    let s = song("hs", 96_000, 120.0, &[], stems);
    write_stem(&lib, &s, "click", |_, _| 0.25);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    write_stem(&lib, &s, "bass", |_, _| 0.2);
    (lib, s)
}

#[test]
fn the_house_source_is_every_group_after_its_house_level_and_never_the_click_and_it_is_delayed() {
    let (lib, s) = house_song("house-source");
    let outputs = vec![output(1, true, OutputKind::House, "house")];
    let st = state(patch(vec![], outputs, 8.0), &[]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 2, no_input());
    rig.ok(EngineCommand::SetGroupLevel(GroupLevel { group: "bass".into(), db: Some(-6.0) }));
    let (cue, play) = cue_and_play(&rig, "hs");
    let out = rig.render(100);
    accepted(cue);
    accepted(play);
    let expected = 0.1 + 0.2 * 0.501_187_2;
    for ch in 0..2 {
        let side = channel(&out, 2, ch);
        assert!(side[..384].iter().all(|x| *x == 0.0), "the 8 ms house delay holds the sum back (side {ch})");
        assert!(side[600..].iter().all(|x| (*x - expected).abs() < 0.002), "side {ch}: {} is not drums + bass at -6 dB, no click", side[600]);
    }
    rig.shutdown();
}

#[test]
fn the_house_source_in_a_mix_is_the_groups_summed_without_the_click() {
    let (lib, s) = house_song("house-mix");
    let st = state(patch(vec![], vec![output(1, false, OutputKind::Monitor, "mix:ana")], 0.0), &[("ana", mix(&[("house", 0.0)], 0.0), safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 1, no_input());
    let (cue, play) = cue_and_play(&rig, "hs");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let out = rig.render(700);
    accepted(cue);
    accepted(play);
    // Safe start is 20 dB down and back to full within 500 ms. The sum 0.3 stays under the -6 dBFS ceiling (0.5); the
    // click (0.25) on top would make it 0.55 and the limiter would show it.
    let late = &channel(&out, 1, 0)[500 * BLOCK..650 * BLOCK];
    assert!(late.iter().all(|x| (*x - 0.3).abs() < 0.01), "house in a mix is drums + bass only: {}", late[0]);
    rig.shutdown();
}

#[test]
fn soloing_the_house_puts_the_undelayed_house_sum_on_the_listen_output_and_never_the_click() {
    let (lib, s) = house_song("solo-house");
    let outputs = vec![output(1, true, OutputKind::House, "house"), output(3, true, OutputKind::Listen, "solo")];
    let st = state(patch(vec![], outputs, 8.0), &[]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 4, no_input());
    let solo = |on| EngineCommand::Solo(SoloSet { source: "house".parse().unwrap(), musician_id: None, on });
    rig.ok(solo(true));
    let (cue, play) = cue_and_play(&rig, "hs");
    let out = rig.render(100);
    accepted(cue);
    accepted(play);
    let listen = channel(&out, 4, 2);
    let house = channel(&out, 4, 0);
    let first = |side: &[f32]| side.iter().position(|x| *x != 0.0).expect("the song plays");
    // The 8 ms house delay holds the house output back by 384 frames; the listen bus takes the sum before it and its
    // limiter's 80-sample look-ahead is all that comes between.
    let lead = first(&house) - first(&listen);
    assert_eq!(lead, 384 - 80, "the listen output is the house sum without the house delay: {lead} frames of lead");
    let expected = 0.1 + 0.2;
    let onsets = &listen[first(&listen)..first(&listen) + 64];
    assert!(onsets.iter().all(|x| (*x - expected).abs() < 0.002), "drums + bass only, never the click: {}", onsets[0]);
    rig.ok(solo(false));
    rig.render(2);
    assert!(peak(&channel(&rig.render(10), 4, 2)) == 0.0, "the solo is off");
    rig.shutdown();
}

#[test]
fn soloing_a_musicians_whole_mix_puts_it_on_the_listen_output() {
    let outputs = vec![output(1, true, OutputKind::Listen, "solo")];
    let p = patch(vec![input(1, false)], outputs, 8.0);
    let st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("solo-mix"), 1, 2, Box::new(|f, _| sine(f, 375.0, 0.2)));
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let solo = |source: &str, on| EngineCommand::Solo(SoloSet { source: source.parse().unwrap(), musician_id: None, on });
    assert!(peak(&rig.render(400)) == 0.0, "nothing on the listen output before a solo");
    rig.ok(solo("mix:ana", true));
    let out = rig.render(400);
    assert!(peak(&channel(&out, 2, 0)[300 * BLOCK..]) > 0.05, "ana's mix is on the listen output");
    rig.ok(solo("mix:ana", false));
    rig.render(2);
    assert!(peak(&rig.render(10)) == 0.0, "the solo is off");
    let reply = rig.engine.send(solo("mix:nobody", true)).blocking_recv().unwrap();
    assert_eq!(reply.unwrap_err().code, ErrorCode::NotFound);
    let reply = rig.engine.send(solo("solo", true)).blocking_recv().unwrap();
    assert_eq!(reply.unwrap_err().code, ErrorCode::UnknownSource);
    rig.shutdown();
}

/// A 240 bpm song (a bar is 48000 samples) whose drums stem follows the bar position (0.1 at a bar line to 0.4 at its
/// end), so a splice into the audio shows as a step in a phone's level.
fn splice_rig(name: &str) -> Rig {
    let lib = temp_dir(name);
    let sections = [("a", SectionKind::Verse, 0, 96_000), ("b", SectionKind::Chorus, 96_000, 144_000)];
    let s = song("ramp", 192_000, 240.0, &sections, vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |f, _| 0.1 + 0.3 * (f % 48_000) as f32 / 48_000.0);
    let st = state(patch(vec![], vec![], 0.0), &[("ana", mix(&[("grp:drums", 0.0)], 0.0), safety(-6.0, 500))]);
    Rig::new(st, catalog(vec![s], vec![]), lib, 0, 1, no_input())
}

/// The first packet carrying the discontinuity flag, if any.
fn first_discontinuity(p: &[(wl_core::packet::Header, Vec<f32>)]) -> Option<usize> {
    p.iter().position(|(h, _)| h.flags & FLAG_DISCONTINUITY != 0)
}

#[test]
fn a_jump_a_loop_pass_and_a_seek_send_no_discontinuity_flag_and_the_audio_moves() {
    // CORE-API 6 and 11 (2026-11-30): a jump, a repeat and a seek splice the audio and the phone's stream goes on;
    // only a device restart and a resync set the flag, so a phone does not drop the whole mix on a jump.
    let rig = splice_rig("splice-flags");
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let (cue, play) = cue_and_play(&rig, "ramp");
    rig.render(300);
    accepted(cue);
    accepted(play);
    let p0 = packets(&mut ana, 300);
    assert!((0.30..0.36).contains(&rms(&p0[290].1)), "mid bar 1 at 0.34: {}", rms(&p0[290].1));

    let jump = rig.transport(jump_to("b", JumpAt::Now));
    rig.render(50);
    accepted(jump);
    let p1 = packets(&mut ana, 50);
    let after_jump = rms(&p1[49].1);
    assert!(after_jump < 0.2, "the jump plays section b near its bar line at 0.1: {after_jump}");

    let looping = rig.transport(TransportCmd::Loop(TransportLoop { section_id: "b".into(), on: true }));
    rig.render(400);
    accepted(looping);
    let p2 = packets(&mut ana, 400);
    let end_of_bar = p2.iter().map(|(_, s)| rms(s)).fold(0.0f32, f32::max);
    assert!(end_of_bar > 0.38, "the looped section runs to the end of its bar at 0.4: {end_of_bar}");
    let after_pass = rms(&p2[399].1);
    assert!(after_pass < 0.2, "the pass starts the section again at 0.1: {after_pass}");

    let unloop = rig.transport(TransportCmd::Loop(TransportLoop { section_id: "b".into(), on: false }));
    rig.render(2);
    accepted(unloop);
    let seek = rig.transport(TransportCmd::Seek(TransportSeek { position: Some(120_000), arr_position: None }));
    rig.render(50);
    accepted(seek);
    let p3 = packets(&mut ana, 52);
    let before_seek = rms(&p3[1].1);
    assert!(before_seek < 0.2, "before the seek the song is near a bar line: {before_seek}");
    let after_seek = rms(&p3[51].1);
    assert!((0.24..0.32).contains(&after_seek), "the seek plays position 120000 at 0.25: {after_seek}");

    let all: Vec<_> = p0.into_iter().chain(p1).chain(p2).chain(p3).collect();
    assert_eq!(all.len(), 802);
    let chunks =
        [("the song start", 0..300), ("the jump", 300..350), ("the loop pass", 350..750), ("the seek", 750..802)];
    let spliced: Vec<&str> =
        chunks.iter().filter(|(_, r)| first_discontinuity(&all[r.clone()]).is_some()).map(|(l, _)| *l).collect();
    assert!(spliced.is_empty(), "the phone's stream goes on, but the flag arrived across {spliced:?}");
    rig.shutdown();
}

#[test]
fn a_song_start_after_a_count_in_and_an_auto_next_start_send_no_discontinuity_flag() {
    // CORE-API 6 and 11 (2026-11-30): a song start is not a splice; the stream goes on. One bar of count-in at
    // 120 bpm is 750 blocks, the first song (96 000 samples) ends 750 blocks later and the next item starts itself.
    let lib = temp_dir("song-start");
    let sections = [("all", SectionKind::Verse, 0, 96_000)];
    let drums = || vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)];
    let a = song("aa", 96_000, 120.0, &sections, drums());
    let b = song("bb", 96_000, 120.0, &sections, drums());
    write_stem(&lib, &a, "drums", |_, _| 0.1);
    write_stem(&lib, &b, "drums", |_, _| 0.2);
    let item = |id: &str, song_id: &str, count_in_bars: u8, transition| SetlistItem {
        id: id.into(),
        song_id: song_id.into(),
        count_in_bars,
        start_section: None,
        transition,
        transition_ms: None,
        end_section: None,
        arrangement_id: None,
        notes: String::new(),
    };
    let items = vec![item("i1", "aa", 1, Transition::AutoNext), item("i2", "bb", 0, Transition::Stop)];
    let list = Setlist { schema: 1, id: "set".into(), name: "set".into(), items };
    let st = state(patch(vec![], vec![], 0.0), &[("ana", mix(&[("grp:drums", 0.0)], 0.0), safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![a, b], vec![list]), lib, 0, 1, no_input());
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let select =
        rig.transport(TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None }));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    rig.render(1600);
    accepted(select);
    accepted(play);
    let p = packets(&mut ana, 1600);
    let one = rms(&p[1000].1);
    assert!((one - 0.1).abs() < 0.005, "the first song plays after its count-in: {one}");
    let two = rms(&p[1590].1);
    assert!((two - 0.2).abs() < 0.005, "the auto next started the second song: {two}");
    if let Some(k) = first_discontinuity(&p) {
        panic!("packet {k} of {} carries the discontinuity flag across a song start", p.len());
    }
    rig.shutdown();
}

/// The section ids of the two wide songs below: 20 sections of 1/4 s each.
const TWENTY: [&str; 20] = [
    "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", //
    "s10", "s11", "s12", "s13", "s14", "s15", "s16", "s17", "s18", "s19",
];

/// A song of 20 sections with 18 stems; group 1 (`g1.wav`) plays `g1(frame)` and every other stem shares one quiet
/// file, so a song is wide without 18 files per song.
fn wide_song(lib: &std::path::Path, id: &str, g1: impl Fn(usize) -> f32) -> Song {
    let sections: Vec<(&str, SectionKind, u64, u64)> = TWENTY
        .iter()
        .enumerate()
        .map(|(i, s)| (*s, SectionKind::Verse, i as u64 * 12_000, (i as u64 + 1) * 12_000))
        .collect();
    let mut stems = vec![stem("g1", StemRole::Drums, Some("g1"), true, 2)];
    for g in 2..=16 {
        let group = format!("g{g}");
        let mut t = stem(&group, StemRole::Keys, Some(&group), true, 1);
        t.file = "fill.wav".into();
        stems.push(t);
    }
    for name in ["click", "guide"] {
        let mut t = stem(name, StemRole::Click, None, false, 1);
        t.file = "fill.wav".into();
        stems.push(t);
    }
    let s = song(id, 240_000, 240.0, &sections, stems);
    write_stem(lib, &s, "g1", |f, _| g1(f));
    write_stem(lib, &s, "g2", |_, _| 0.01);
    s
}

#[test]
fn the_last_section_and_the_start_of_the_next_song_play_from_loaded_pages() {
    let lib = temp_dir("loaded");
    // The playing song is silent until its last section, so silence after the jump can only be a page that is not
    // loaded; the song after this one plays 0.3 from its first sample.
    let songs = vec![
        wide_song(&lib, "s0", |f| if f < 228_000 { 0.0 } else { 0.4 }),
        wide_song(&lib, "s1", |_| 0.2),
        wide_song(&lib, "s2", |_| 0.3),
    ];
    let item = |id: &str, song_id: &str, transition| SetlistItem {
        id: id.into(),
        song_id: song_id.into(),
        count_in_bars: 0,
        start_section: None,
        transition,
        transition_ms: None,
        end_section: None,
        arrangement_id: None,
        notes: String::new(),
    };
    let items = vec![item("i1", "s0", Transition::AutoNext), item("i2", "s1", Transition::AutoNext), item("i3", "s2", Transition::Stop)];
    let list = Setlist { schema: 1, id: "set".into(), name: "set".into(), items };
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:g1")], 0.0), &[]);
    let rig = Rig::new(st, catalog(songs, vec![list]), lib, 0, 2, no_input());
    let select =
        rig.transport(TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None }));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    rig.render(40);
    accepted(select);
    accepted(play);
    let out = rig.render(20);
    assert!(peak(&channel(&out, 2, 0)) == 0.0, "the song is silent before its last section");

    // After the flush the reader holds every section head, the far end of the song included: the jump lands on pages.
    let jump = rig.transport(jump_to("s19", JumpAt::Now));
    let out = rig.render(1);
    accepted(jump);
    let left = channel(&out, 2, 0);
    assert!(peak(&left) > 0.1, "the first block of the last section came from loaded pages: {}", peak(&left));
    let out = rig.render(3);
    let left = &channel(&out, 2, 0)[BLOCK..];
    assert!(left.iter().all(|x| (*x - 0.4).abs() < 1e-6), "the last section plays on: {:?}", &left[..4]);

    // Two items ahead: the one chosen with next (item 2) and the following one by default (item 1) both stay
    // loaded; the song ends and item 2 starts by itself, its first block from the pool.
    for _ in 0..2 {
        let next = rig.transport(TransportCmd::Next);
        rig.render(1);
        accepted(next);
    }
    let out = rig.render(200);
    let left = channel(&out, 2, 0);
    let start = left.iter().position(|x| (*x - 0.3).abs() < 1e-6).expect("the next song starts");
    assert!(left[start - 1] > 0.39, "the song before it plays to its end: {}", left[start - 1]);
    let first = &left[start..start + BLOCK];
    assert!(first.iter().all(|x| (*x - 0.3).abs() < 1e-6), "the next song starts from loaded pages");
    rig.shutdown();
}

/// A song silent until `from` and 0.4 from there on: silence after that start can only be a page not loaded.
fn silent_until(lib: &std::path::Path, from: u64) -> Song {
    let sections = [("top", SectionKind::Verse, 0, from), ("late", SectionKind::Verse, from, 240_000)];
    let s = song("s0", 240_000, 120.0, &sections, vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(lib, &s, "drums", |f, _| if f as u64 >= from { 0.4 } else { 0.0 });
    s
}

/// A one-item setlist whose item starts at the late section.
fn late_setlist() -> Setlist {
    let item = SetlistItem {
        id: "i1".into(),
        song_id: "s0".into(),
        count_in_bars: 0,
        start_section: Some("late".into()),
        transition: Transition::Stop,
        transition_ms: None,
        end_section: None,
        arrangement_id: None,
        notes: String::new(),
    };
    Setlist { schema: 1, id: "set".into(), name: "set".into(), items: vec![item] }
}

/// The rig of the two tests below: one song, house output 1, the item ready.
fn late_rig(name: &str) -> Rig {
    let lib = temp_dir(name);
    let s = silent_until(&lib, 120_000);
    let st = state(patch(vec![], vec![output(1, false, OutputKind::House, "grp:drums")], 0.0), &[]);
    Rig::new(st, catalog(vec![s], vec![late_setlist()]), lib, 0, 1, no_input())
}

/// The first second plays with no gap: every sample at the level of the first one, which is not silence.
fn a_full_second(left: &[f32], what: &str) {
    let level = left[0].abs();
    assert!(level > 0.1, "{what}: the first sample is silence");
    let second = &left[..RATE];
    if let Some(i) = second.iter().position(|x| (x.abs() - level).abs() > 1e-3) {
        panic!("{what}: sample {i} of the first second is {} where {level} is expected", second[i]);
    }
}

#[test]
fn an_item_that_starts_at_a_late_section_plays_its_first_second_from_loaded_pages() {
    let rig = late_rig("late-start");
    let select =
        rig.transport(TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None }));
    rig.render(4);
    accepted(select);
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    let out = rig.render(400);
    accepted(play);
    a_full_second(&channel(&out, 1, 0), "an item starting at a late section");
    rig.shutdown();
}

// ---- stem groups: the ears and the house (CORE-API 4 and 11, 2026-11-30) ----

/// A song of constant drums (0.1) and bass (0.2), both in the house. The house delay is 0 so the checks read samples
/// directly.
fn group_song(name: &str) -> (std::path::PathBuf, Song) {
    let lib = temp_dir(name);
    let stems = vec![
        stem("drums", StemRole::Drums, Some("drums"), true, 2),
        stem("bass", StemRole::Bass, Some("bass"), true, 2),
    ];
    let s = song("gs", 480_000, 120.0, &[], stems);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    write_stem(&lib, &s, "bass", |_, _| 0.2);
    (lib, s)
}

/// `group_song` with this patch, ana's mix, and these saved group mutes.
fn group_rig(
    name: &str,
    outputs: Vec<PatchOutput>,
    sends: &[(&str, f32)],
    ceiling_db: f32,
    save: &[(&str, bool)],
) -> Rig {
    let (lib, s) = group_song(name);
    let m = mix(sends, 0.0);
    let mut st = state(patch(vec![], outputs, 0.0), &[("ana", m, safety(ceiling_db, 500))]);
    for (group, on) in save {
        st.group_mutes.insert(group.to_string(), *on);
    }
    Rig::new(st, catalog(vec![s], vec![]), lib, 0, 4, no_input())
}

/// The drums group on a stereo house output 1-2 and ana's mix on a mono monitor output 3.
fn drums_house_and_monitor() -> Vec<PatchOutput> {
    vec![output(1, true, OutputKind::House, "grp:drums"), output(3, false, OutputKind::Monitor, "mix:ana")]
}

fn set_level(rig: &Rig, group: &str, db: Option<f32>) {
    rig.ok(EngineCommand::SetGroupLevel(GroupLevel { group: group.into(), db }));
}

fn set_mute(rig: &Rig, group: &str, on: bool) {
    rig.ok(EngineCommand::SetGroupMute(GroupMute { group: group.into(), on }));
}

/// Plays the song and settles: the last 300 blocks of output are the test's to read.
fn play_settled(rig: &Rig) -> Vec<f32> {
    let (cue, play) = cue_and_play(rig, "gs");
    rig.render(300);
    accepted(cue);
    accepted(play);
    rig.render(300)
}

#[test]
fn a_groups_house_output_follows_its_level_null_and_mute_and_the_ears_never_move() {
    // The house of a group is its `house: true` stems after the level and the mute; its ears are every stem of the
    // group, whatever the level (CORE-API 4 and 11). A monitor output is a listener path, so it is the ears.
    let rig = group_rig("grp-house", drums_house_and_monitor(), &[("grp:drums", 0.0)], -6.0, &[]);
    let mut phone = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let full = play_settled(&rig);
    let ear = channel(&full, 4, 2);
    assert!(ear[250 * BLOCK..].iter().all(|x| (*x - 0.1).abs() < 1e-6), "the ears at 0 dB: {}", ear[250 * BLOCK]);
    let house = channel(&full, 4, 0);
    assert!(house[250 * BLOCK..].iter().all(|x| (*x - 0.1).abs() < 1e-6), "the house at 0 dB: {}", house[250 * BLOCK]);
    let first_phone: Vec<f32> = packets(&mut phone, 300).into_iter().skip(250).flat_map(|(_, s)| s).collect();
    assert!(first_phone.iter().all(|x| (*x - 0.1).abs() < 1e-4), "the phone at 0 dB: {}", first_phone[0]);

    for (db, expected, what) in [(Some(-6.0), 0.1 * 0.501_187_2, "-6 dB"), (None, 0.0, "Ears only (null)")] {
        set_level(&rig, "drums", db);
        let out = rig.render(100);
        let house = channel(&out, 4, 0);
        assert!(
            house[2 * BLOCK..].iter().all(|x| (*x - expected).abs() < 1e-5),
            "the house output at {what}: {} is not {expected}",
            house[100]
        );
        let ear = channel(&out, 4, 2);
        assert!(ear.iter().all(|x| (*x - 0.1).abs() < 1e-6), "the ears at {what}: {}", ear[100]);
        let phone: Vec<f32> = packets(&mut phone, 100).into_iter().flat_map(|(_, s)| s).collect();
        assert!(phone.iter().all(|x| (*x - 0.1).abs() < 1e-4), "the phone at {what}: {}", phone[0]);
    }
    set_level(&rig, "drums", Some(0.0));
    rig.render(100);
    set_mute(&rig, "drums", true);
    let out = rig.render(100);
    assert!(channel(&out, 4, 0)[2 * BLOCK..].iter().all(|x| *x == 0.0), "muted, the house output is silent");
    assert!(channel(&out, 4, 2).iter().all(|x| (*x - 0.1).abs() < 1e-6), "muted, the ears are not");
    let phone: Vec<f32> = packets(&mut phone, 100).into_iter().flat_map(|(_, s)| s).collect();
    assert!(phone[2 * BLOCK * 2..].iter().all(|x| (*x - 0.1).abs() < 1e-4), "muted, the phone packet is not");
    rig.shutdown();
}

#[test]
fn every_level_and_mute_leaves_the_ears_bit_identical() {
    // The same run four times: 0 dB, -6 dB, null and muted change the house and not one sample of the ears, on a
    // monitor output or in a phone packet (CORE-API 11, 2026-11-30).
    let run = |name: &str, db: Option<f32>, mute: bool| -> (Vec<f32>, Vec<f32>) {
        let rig = group_rig(name, drums_house_and_monitor(), &[("grp:drums", 0.0), ("grp:bass", 0.0)], -6.0, &[]);
        let mut phone = rig.engine.phone_audio("ana");
        rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
        set_level(&rig, "drums", db);
        set_mute(&rig, "drums", mute);
        let out = play_settled(&rig);
        let monitor = channel(&out, 4, 2);
        let p = packets(&mut phone, 300);
        let seqs: Vec<u32> = p.iter().map(|(h, _)| h.seq).collect();
        for pair in seqs.windows(2) {
            assert_eq!(pair[1], pair[0] + 1, "{name}: the packet stream has a gap");
        }
        (monitor, p.into_iter().flat_map(|(_, s)| s).collect())
    };
    let (ear, phone) = run("ears-ref", Some(0.0), false);
    assert!(ear.iter().any(|x| *x != 0.0), "the monitor output played the song");
    assert!(phone.iter().any(|x| *x != 0.0), "the phone played the song");
    let runs = [("ears-m6", Some(-6.0), false), ("ears-null", None, false), ("ears-muted", Some(0.0), true)];
    for (name, db, mute) in runs {
        let (ear_x, phone_x) = run(name, db, mute);
        assert_eq!(ear_x, ear, "{name}: the monitor output changed");
        assert_eq!(phone_x, phone, "{name}: the phone packet changed");
    }
}

#[test]
fn a_mix_with_the_house_source_follows_the_group_level_and_mute() {
    // `house` is the sum after the level and the mute, so a mix that names it follows them (CORE-API 11, 2026-11-30).
    let rig = group_rig("house-mix-follow", drums_house_and_monitor(), &[("house", 0.0)], 0.0, &[]);
    let full = play_settled(&rig);
    let house = channel(&full, 4, 2);
    assert!(house[250 * BLOCK..].iter().all(|x| (*x - 0.3).abs() < 1e-6), "drums + bass: {}", house[250 * BLOCK]);
    set_level(&rig, "bass", Some(-6.0));
    let out = rig.render(100);
    let expected = 0.1 + 0.2 * 0.501_187_2;
    assert!(
        channel(&out, 4, 2)[2 * BLOCK..].iter().all(|x| (*x - expected).abs() < 1e-5),
        "the mix follows the level: {}",
        channel(&out, 4, 2)[100]
    );
    set_mute(&rig, "bass", true);
    let out = rig.render(100);
    assert!(
        channel(&out, 4, 2)[2 * BLOCK..].iter().all(|x| (*x - 0.1).abs() < 1e-6),
        "the mix follows the mute: {}",
        channel(&out, 4, 2)[100]
    );
    set_mute(&rig, "drums", true);
    let out = rig.render(100);
    assert!(channel(&out, 4, 2)[2 * BLOCK..].iter().all(|x| *x == 0.0), "both muted, `house` in a mix is silence");
    rig.shutdown();
}

#[test]
fn a_stem_with_house_false_is_heard_in_a_mix_and_silent_on_the_house_and_in_house() {
    // A stem with `house: false` plays in its group's ears and never in the house: not on a `grp:*` house output and
    // not in the `house` sum (CORE-API 11, 2026-11-30; SONG-PACKAGE 3).
    let lib = temp_dir("no-house");
    let stems = vec![
        stem("drums", StemRole::Drums, Some("drums"), true, 2),
        stem("bass", StemRole::Bass, Some("bass"), false, 2),
    ];
    let s = song("nh", 480_000, 120.0, &[], stems);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    write_stem(&lib, &s, "bass", |_, _| 0.2);
    let outputs = vec![
        output(1, true, OutputKind::House, "grp:bass"),
        output(3, true, OutputKind::House, "grp:drums"),
        output(5, false, OutputKind::Monitor, "mix:ana"),
        output(6, false, OutputKind::Monitor, "mix:ben"),
    ];
    let m = mix(&[("grp:bass", 0.0), ("grp:drums", 0.0)], 0.0);
    let st = state(
        patch(vec![], outputs, 0.0),
        &[("ana", m, safety(0.0, 500)), ("ben", mix(&[("house", 0.0)], 0.0), safety(0.0, 500))],
    );
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 6, no_input());
    let (cue, play) = cue_and_play(&rig, "nh");
    rig.render(400);
    accepted(cue);
    accepted(play);
    let out = rig.render(300);
    for ch in 0..2 {
        assert!(
            channel(&out, 6, ch).iter().all(|x| *x == 0.0),
            "a `house: false` stem is silent on its group's house output"
        );
        let house = &channel(&out, 6, ch + 2)[250 * BLOCK..];
        assert!(house.iter().all(|x| (*x - 0.1).abs() < 1e-6), "the house stem is there");
    }
    let ears = channel(&out, 6, 4);
    let ears = &ears[250 * BLOCK..];
    assert!(ears.iter().all(|x| (*x - 0.3).abs() < 1e-6), "both stems are in the ears: {}", ears[0]);
    let house = channel(&out, 6, 5);
    assert!(
        house[250 * BLOCK..].iter().all(|x| (*x - 0.1).abs() < 1e-6),
        "`house` in a mix is the house stem only: {}",
        house[250 * BLOCK]
    );
    rig.shutdown();
}

#[test]
fn click_and_guide_are_in_the_ears_and_never_in_a_group_house_output_or_the_house_sum() {
    // The click and the guide are in every ear and never in the house, and they are in no stem group at all (CORE-API
    // 4 and 11; SONG-PACKAGE 3: `group: null`, `house: false`).
    let lib = temp_dir("click-guide-groups");
    let stems = vec![
        stem("click", StemRole::Click, None, false, 2),
        stem("guide", StemRole::Guide, None, false, 2),
        stem("drums", StemRole::Drums, Some("drums"), true, 2),
    ];
    let s = song("cg2", 480_000, 120.0, &[], stems);
    write_stem(&lib, &s, "click", |_, _| 0.25);
    write_stem(&lib, &s, "guide", |_, _| 0.5);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    let outputs = vec![
        output(1, true, OutputKind::House, "grp:drums"),
        output(3, true, OutputKind::House, "house"),
        output(5, false, OutputKind::Monitor, "mix:ana"),
    ];
    let mut m = mix(&[("click", 0.0), ("guide", 0.0), ("grp:drums", 0.0)], 0.0);
    m.ceiling_db = 0.0;
    let st = state(patch(vec![], outputs, 0.0), &[("ana", m, safety(0.0, 500))]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 5, no_input());
    let (cue, play) = cue_and_play(&rig, "cg2");
    rig.render(400);
    accepted(cue);
    accepted(play);
    let out = rig.render(300);
    for (ch, what) in [(0, "a group's house output"), (2, "the house sum")] {
        let side = &channel(&out, 5, ch)[250 * BLOCK..];
        assert!(side.iter().all(|x| (*x - 0.1).abs() < 1e-6), "{what} is the drums only: {}", side[0]);
    }
    let ears = &channel(&out, 5, 4)[250 * BLOCK..];
    assert!(ears.iter().all(|x| (*x - 0.85).abs() < 1e-6), "the ears carry click, guide and drums: {}", ears[0]);
    rig.shutdown();
}

#[test]
fn a_queued_select_by_item_id_loads_that_item_before_it_plays() {
    let rig = late_rig("select-by-id");
    // Selected by id and played at once: nothing has applied yet, so only the queued select can load the item.
    let select = rig.transport(TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: None, item_id: Some("i1".into()) }));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    let out = rig.render(400);
    accepted(select);
    accepted(play);
    a_full_second(&channel(&out, 1, 0), "an item selected by id");
    rig.shutdown();
}

#[test]
fn a_next_item_queued_behind_a_repeat_is_loaded_before_it_starts() {
    // A vamp that lets the last section end hides the queued item from `pending` until the song is over; the item is
    // not the row after the one that plays, and a save gives it new pages while it waits. It starts from loaded pages
    // all the same.
    let lib = temp_dir("queued-item");
    let sections = [("x", SectionKind::Verse, 0, 48_000), ("y", SectionKind::Chorus, 48_000, 96_000)];
    let drums = || vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)];
    let a = song("a", 96_000, 240.0, &sections, drums());
    let b = song("b", 96_000, 240.0, &[], drums());
    let c = song("c", 240_000, 240.0, &[], drums());
    for (s, amp) in [(&a, 0.1), (&b, 0.2), (&c, 0.4)] {
        write_stem(&lib, s, "drums", |_, _| amp);
    }
    let item = |id: &str, song_id: &str, transition| SetlistItem {
        id: id.into(),
        song_id: song_id.into(),
        count_in_bars: 0,
        start_section: None,
        transition,
        transition_ms: None,
        end_section: None,
        arrangement_id: None,
        notes: String::new(),
    };
    let items = vec![item("i1", "a", Transition::AutoNext), item("i2", "b", Transition::Stop), item("i3", "c", Transition::Stop)];
    let list = Setlist { schema: 1, id: "set".into(), name: "set".into(), items };
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![a.clone(), b.clone(), c.clone()], vec![list.clone()]), lib.clone(), 0, 2, no_input());
    let pick = |index| TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(index), item_id: None });
    let vamp = |on| TransportCmd::Vamp(TransportVamp { on });
    let select = rig.transport(pick(0));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    rig.render(400); // into the last section
    accepted(select);
    accepted(play);
    let on = rig.transport(vamp(true));
    let next = rig.transport(pick(2));
    rig.render(40);
    accepted(on);
    accepted(next);

    // The queued song is imported again: new pages.
    reimport_stem(&lib, &c, "drums", 0.4, 4_800);
    rig.ok(EngineCommand::SetCatalog(catalog(vec![a, b, c], vec![list])));
    let off = rig.transport(vamp(false));
    let out = rig.render(1200);
    accepted(off);
    let left = channel(&out, 2, 0);
    let end = left.iter().position(|x| (*x - 0.1).abs() > 1e-3).expect("the first song ends");
    a_full_second(&left[end..], "an item queued behind a repeat");
    assert!((left[end] - 0.4).abs() < 1e-3, "it is the queued song that starts: {}", left[end]);
    rig.shutdown();
}

#[test]
fn every_group_at_0_db_with_hot_stems_stays_under_the_ceiling_in_a_mix() {
    // Three groups at 0 dB, each stem hot: the mix's limiter still holds the musician's -6 dBFS ceiling (CORE-API 8).
    let lib = temp_dir("ceiling-groups");
    let stems = vec![
        stem("drums", StemRole::Drums, Some("drums"), true, 2),
        stem("bass", StemRole::Bass, Some("bass"), true, 2),
        stem("keys", StemRole::Keys, Some("keys"), true, 2),
    ];
    let s = song("hot", 480_000, 120.0, &[], stems);
    for id in ["drums", "bass", "keys"] {
        write_stem(&lib, &s, id, |_, _| 0.5);
    }
    let outputs = vec![output(1, false, OutputKind::Monitor, "mix:ana")];
    let m = mix(&[("grp:drums", 0.0), ("grp:bass", 0.0), ("grp:keys", 0.0)], 0.0);
    let st = state(patch(vec![], outputs, 0.0), &[("ana", m, safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 1, no_input());
    let (cue, play) = cue_and_play(&rig, "hot");
    rig.render(400);
    accepted(cue);
    accepted(play);
    let out = rig.render(300);
    let mix = &channel(&out, 1, 0)[250 * BLOCK..];
    let loudest = peak(mix);
    assert!(loudest <= CEILING_6 * 1.01, "the mix holds the ceiling: {loudest}");
    assert!(loudest > 0.45, "the limiter is working, not the song missing: {loudest}");
    rig.shutdown();
}

#[test]
fn a_group_mute_keeps_its_level_so_unmute_returns_to_it() {
    // The mute is a house gain on top of the level, never a change of the level (CORE-API 11, 2026-11-30).
    let rig = group_rig("mute-keeps-level", drums_house_and_monitor(), &[("grp:drums", 0.0)], -6.0, &[]);
    set_level(&rig, "drums", Some(-6.0));
    let out = play_settled(&rig);
    let expected = 0.1 * 0.501_187_2;
    assert!(
        channel(&out, 4, 0)[250 * BLOCK..].iter().all(|x| (*x - expected).abs() < 1e-5),
        "at -6 dB in the house: {}",
        channel(&out, 4, 0)[250 * BLOCK]
    );
    set_mute(&rig, "drums", true);
    let out = rig.render(100);
    assert!(channel(&out, 4, 0)[2 * BLOCK..].iter().all(|x| *x == 0.0), "muted, the house output is silent");
    set_mute(&rig, "drums", false);
    let out = rig.render(100);
    assert!(
        channel(&out, 4, 0)[2 * BLOCK..].iter().all(|x| (*x - expected).abs() < 1e-5),
        "unmuted, the level is back: {}",
        channel(&out, 4, 0)[100]
    );
    rig.shutdown();
}

#[test]
fn a_saved_group_mute_silences_the_house_from_the_start() {
    // The saved mutes reach the engine at start (CORE-API 1: after a restart everything comes back as saved).
    let saves = [("drums", true), ("bass", false)];
    let rig = group_rig("saved-mute", drums_house_and_monitor(), &[("grp:drums", 0.0)], -6.0, &saves);
    let out = play_settled(&rig);
    assert!(channel(&out, 4, 0).iter().all(|x| *x == 0.0), "the saved mute keeps the group out of the house");
    assert!(channel(&out, 4, 2)[250 * BLOCK..].iter().all(|x| (*x - 0.1).abs() < 1e-6), "and not out of the ears");
    set_mute(&rig, "drums", false);
    let out = rig.render(100);
    assert!(
        channel(&out, 4, 0)[2 * BLOCK..].iter().all(|x| (*x - 0.1).abs() < 1e-6),
        "unmuted, the saved level 0 dB is there: {}",
        channel(&out, 4, 0)[100]
    );
    rig.shutdown();
}

#[test]
fn a_group_mute_ramps_the_house_without_a_click() {
    // "The house gain ramps over a block or more without a click" (CORE-API 11, 2026-11-30): the block where the mute
    // lands holds intermediate samples and no step of it jumps.
    let rig = group_rig("mute-ramp", drums_house_and_monitor(), &[("grp:drums", 0.0)], -6.0, &[]);
    play_settled(&rig);
    set_mute(&rig, "drums", true);
    let out = rig.render(4);
    let house = channel(&out, 4, 0);
    let mut worst: f32 = 0.0;
    for pair in house.windows(2) {
        worst = worst.max((pair[1] - pair[0]).abs());
    }
    assert!(worst <= 0.1 / BLOCK as f32 * 1.01, "no sample-to-sample step: {worst} in {} frames", house.len());
    assert!(house.iter().any(|x| *x > 0.0 && *x < 0.1), "the mute ramps through intermediate levels");
    assert_eq!(house[house.len() - 1], 0.0, "and reaches silence");
    rig.shutdown();
}

/// The newest meter frame the stream has seen (it is drained first).
fn last_meters(ev: &mut broadcast::Receiver<EngineEvent>) -> wl_audio::Meters {
    let mut last = None;
    while let Ok(e) = ev.try_recv() {
        if let EngineEvent::Meters(m) = e {
            last = Some(m);
        }
    }
    last.expect("the engine published a meter frame")
}

#[test]
fn the_group_meters_are_the_house_after_the_level_and_the_ears_before_it() {
    // CORE-API 11 (2026-11-30): the engineer's `groups` meter is the house buffer, after the level and the mute; its
    // `group_sources` meter is the ears, so a house change never moves what a musician is shown.
    let rig = group_rig("meters-house-ears", drums_house_and_monitor(), &[("grp:drums", 0.0)], -6.0, &[]);
    let mut ev = rig.events.resubscribe();
    play_settled(&rig);
    rig.render(100);
    let m = last_meters(&mut ev);
    let house = m.groups["drums"].expect("the drums in the house");
    let ears = m.group_sources["drums"].expect("the drums in the ears");
    assert!((house + 20.0).abs() < 0.5, "at 0 dB the house meter is the stem: {house}");
    assert!((ears + 20.0).abs() < 0.5, "and so is the ear meter: {ears}");

    set_level(&rig, "drums", Some(-6.0));
    rig.render(100);
    let m = last_meters(&mut ev);
    let house = m.groups["drums"].expect("the drums in the house");
    let ears = m.group_sources["drums"].expect("the drums in the ears");
    assert!((house + 26.0).abs() < 0.5, "the house meter follows the level: {house}");
    assert!((ears + 20.0).abs() < 0.5, "the ear meter does not: {ears}");

    set_mute(&rig, "drums", true);
    rig.render(100);
    let m = last_meters(&mut ev);
    assert_eq!(m.groups["drums"], None, "muted, the house meter is silence");
    let ears = m.group_sources["drums"].expect("the drums in the ears");
    assert!((ears + 20.0).abs() < 0.5, "the ears still play: {ears}");
    rig.shutdown();
}

// ---- the live stem levels: tracks.set_stem (CORE-API 11, 2026-11-30) ----

/// A song of constant `drums` (0.1) and `bass` (0.2) in two house groups, both stems stereo.
fn two_stem_song(name: &str) -> (std::path::PathBuf, Song) {
    let lib = temp_dir(name);
    let stems = vec![
        stem("drums", StemRole::Drums, Some("drums"), true, 2),
        stem("bass", StemRole::Bass, Some("bass"), true, 2),
    ];
    let s = song("ts", 480_000, 120.0, &[], stems);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    write_stem(&lib, &s, "bass", |_, _| 0.2);
    (lib, s)
}

/// `two_stem_song` with the drums on stereo house output 1-2, the bass on 3-4, and ana's mix (the drums only) on her
/// phone.
fn stem_rig(name: &str, ceiling_db: f32) -> Rig {
    let (lib, s) = two_stem_song(name);
    let outputs = vec![
        output(1, true, OutputKind::House, "grp:drums"),
        output(3, true, OutputKind::House, "grp:bass"),
    ];
    let m = mix(&[("grp:drums", 0.0)], 0.0);
    let st = state(patch(vec![], outputs, 0.0), &[("ana", m, safety(ceiling_db, 500))]);
    Rig::new(st, catalog(vec![s], vec![]), lib, 0, 4, no_input())
}

/// One stem's level and mute, as `tracks.set_stem` sends them.
fn set_stem(rig: &Rig, song_id: &str, stem_id: &str, db: Db, mute: bool) -> wl_audio::ReplyRx {
    rig.send(EngineCommand::SetStemLevel { song_id: song_id.into(), stem_id: stem_id.into(), db, mute })
}

#[test]
fn a_muted_stem_is_exactly_silent_in_the_house_and_in_an_ear_after_its_ramp() {
    // The drums go out on a house output and into ana's ear on their own: muted, both are silence, sample for sample
    // (CORE-API 11, 2026-11-30), while the bass plays on beside them.
    let rig = stem_rig("stem-mute", -6.0);
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let (cue, play) = cue_and_play(&rig, "ts");
    rig.render(300);
    accepted(cue);
    accepted(play);
    rig.render(300);
    // The stream starts now: its queue holds nothing from before the mute.
    let mut ana = rig.engine.phone_audio("ana");
    let before = rig.render(10);
    packets(&mut ana, 10);
    let drums = channel(&before, 4, 0);
    assert!(drums.iter().all(|x| (*x - 0.1).abs() < 1e-6), "the drums in the house: {}", drums[5]);
    set_stem(&rig, "ts", "drums", None, true).blocking_recv().unwrap().expect("set_stem accepted");
    // 10 ms of ramp, then exactly nothing.
    rig.render(4);
    let after = rig.render(40);
    for (ch, what) in [(0, "out 1"), (1, "out 2")] {
        let side = channel(&after, 4, ch);
        assert!(side.iter().all(|x| *x == 0.0), "the drums muted: {what} is silence ({})", side[10]);
    }
    let bass = channel(&after, 4, 2);
    assert!(bass.iter().all(|x| (*x - 0.2).abs() < 1e-6), "the bass plays on: {}", bass[10]);
    let ears = packets(&mut ana, 40);
    for (k, (header, s)) in ears[6..].iter().enumerate() {
        assert!(s.iter().all(|x| *x == 0.0), "packet {k} of the ear is silence");
        assert!(header.flags & FLAG_SILENCE != 0, "packet {k} of the ear carries the silence flag");
    }
    rig.shutdown();
}

/// The frames of `x` that are strictly between 0 and `full`, and the largest step between two of them: a ramp's
/// length and its own step.
fn ramp(x: &[f32], full: f32) -> (usize, f32) {
    let mut frames = 0;
    let mut step = 0.0f32;
    for w in x.windows(2) {
        let (a, b) = (w[0].abs(), w[1].abs());
        step = step.max((b - a).abs());
        if a > 0.0 && a < full {
            frames += 1;
        }
    }
    (frames, step)
}

#[test]
fn a_mute_ramps_down_in_10_ms_and_an_un_mute_up_in_250_ms_without_a_step_larger_than_its_own() {
    // 10 ms down, 250 ms up (CORE-API 11, 2026-11-30), linearly, and never a step bigger than the ramp's own.
    let lib = temp_dir("stem-ramps");
    let s = song("dr", 480_000, 120.0, &[], vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |_, _| 0.5);
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "dr");
    rig.render(300);
    accepted(cue);
    accepted(play);
    rig.render(300);

    set_stem(&rig, "dr", "drums", None, true).blocking_recv().unwrap().expect("set_stem accepted");
    let down = channel(&rig.render(20), 2, 0);
    let (frames, step) = ramp(&down, 0.5);
    assert!((478..=480).contains(&frames), "a mute ramps down over 10 ms: {frames} frames");
    assert!(step <= 2.0 * 0.5 / 480.0, "no step larger than the ramp's own (its last frame lands exactly): {step}");
    assert!(down[9 * BLOCK..].iter().all(|x| *x == 0.0), "muted, exactly silence");

    set_stem(&rig, "dr", "drums", Some(0.0), false).blocking_recv().unwrap().expect("set_stem accepted");
    let up = channel(&rig.render(120), 2, 0);
    let (frames, step) = ramp(&up, 0.5);
    assert!((11_998..=12_000).contains(&frames), "an un-mute ramps up over 250 ms: {frames} frames");
    assert!(step <= 2.0 * 0.5 / 12_000.0, "no step larger than the ramp's own (its last frame lands exactly): {step}");
    assert!((up[110 * BLOCK] - 0.5).abs() < 1e-6, "back at its level: {}", up[110 * BLOCK]);
    rig.shutdown();
}

#[test]
fn a_stem_level_change_mid_song_moves_the_ears_and_the_house_alike() {
    // A stem's level is before its group, so the ears and the house follow it together (CORE-API 11, 2026-11-30).
    let mut rig = stem_rig("stem-level", -6.0);
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let (cue, play) = cue_and_play(&rig, "ts");
    rig.render(300);
    accepted(cue);
    accepted(play);
    rig.render(300);
    let mut ana = rig.engine.phone_audio("ana");
    rig.render(20);
    let ears_before = peak(&packets(&mut ana, 20).iter().flat_map(|(_, s)| s.clone()).collect::<Vec<f32>>());
    set_stem(&rig, "ts", "drums", Some(-6.0), false).blocking_recv().unwrap().expect("set_stem accepted");
    rig.render(40);
    let after = rig.render(40);
    let house = channel(&after, 4, 0);
    let want = 0.1 * 10f32.powf(-6.0 / 20.0);
    assert!(house.iter().all(|x| (*x - want).abs() < 1e-6), "the house follows: {}", house[10]);
    // Past the 10 ms ramp (5 packets at most).
    let more = packets(&mut ana, 40);
    let _ = more;
    let ears_after = peak(&more[10..].iter().flat_map(|(_, s)| s.clone()).collect::<Vec<f32>>());
    let ratio = ears_after / ears_before;
    assert!((ratio - 10f32.powf(-6.0 / 20.0)).abs() < 1e-3, "the ear follows too: {ratio}");
    // The engineer's stem meter is after the level too (`meters.stems`).
    let drums = last_meters(&mut rig.events).stems.get("drums").copied().flatten().expect("the drums' meter");
    assert!((drums - (20.0 * 0.1f32.log10() - 6.0)).abs() < 0.5, "the stem meter: {drums} dB");
    rig.shutdown();
}

#[test]
fn a_catalog_swap_mid_ramp_keeps_the_gain_continuous() {
    // A save during a stem's ramp never steps the ears: the ramp carries on where it was (CORE-API 11, 2026-11-30).
    let lib = temp_dir("stem-swap");
    let s = song("sw", 480_000, 120.0, &[], vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |_, _| 0.5);
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s.clone()], vec![]), lib, 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "sw");
    rig.render(300);
    accepted(cue);
    accepted(play);
    rig.render(300);
    set_stem(&rig, "sw", "drums", None, true).blocking_recv().unwrap().expect("set_stem accepted");
    // The swap lands one block into the 10 ms ramp.
    let mut out = channel(&rig.render(1), 2, 0);
    rig.ok(EngineCommand::SetCatalog(catalog(vec![s], vec![])));
    out.extend(channel(&rig.render(20), 2, 0));
    let (frames, step) = ramp(&out, 0.5);
    assert!(step <= 2.0 * 0.5 / 480.0, "the ramp never steps: {step}");
    assert!((479..=481).contains(&frames), "10 ms of ramp in all, the swap included: {frames} frames");
    assert!(out[8 * BLOCK..].iter().all(|x| *x == 0.0), "muted, exactly silence");
    rig.shutdown();
}

/// The largest step between two neighbouring samples of `x`.
fn worst_step(x: &[f32]) -> f32 {
    x.windows(2).fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs()))
}

/// A 240 bpm song whose drums are a constant 0.5, on stereo house output 1-2 and in ana's ear: both sides of a jump
/// are the same audio, so every splice of this song steps by the same amount.
fn splice_stem_rig(name: &str) -> Rig {
    let lib = temp_dir(name);
    let sections = [("a", SectionKind::Verse, 0, 48_000), ("b", SectionKind::Chorus, 48_000, 96_000)];
    let s = song("sp", 96_000, 240.0, &sections, vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |_, _| 0.5);
    let outputs = vec![output(1, true, OutputKind::House, "grp:drums")];
    let m = mix(&[("grp:drums", 0.0)], 0.0);
    let st = state(patch(vec![], outputs, 0.0), &[("ana", m, safety(0.0, 500))]);
    Rig::new(st, catalog(vec![s], vec![]), lib, 0, 2, no_input())
}

/// The left side of a phone's packets, one sample a frame.
fn ear_left(p: &[(wl_core::packet::Header, Vec<f32>)]) -> Vec<f32> {
    p.iter().flat_map(|(_, s)| s.iter().step_by(2).copied().collect::<Vec<f32>>()).collect()
}

#[test]
fn a_mute_and_an_un_mute_landing_on_a_jumps_splice_ramp_once_per_block() {
    // A block that plans two runs of the same song (a jump's 5 ms splice) gives a stem's part the same gain for a
    // frame in both, and moves its ramp on once per block: a mute and an un-mute landing on a splice take their own
    // full 10 ms and 250 ms and never step more than the splice's own step plus theirs (CORE-API 11, 2026-11-30).
    let rig = splice_stem_rig("stem-splice-ramp");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let (cue, play) = cue_and_play(&rig, "sp");
    rig.render(300);
    accepted(cue);
    accepted(play);
    // A jump alone: the largest step its crossfade makes, which every jump of this song makes.
    let jump = rig.transport(jump_to("b", JumpAt::Now));
    let spliced = worst_step(&channel(&rig.render(4), 2, 0));
    accepted(jump);
    assert!((0.001..0.01).contains(&spliced), "a splice of two 0.5 copies steps as its crossfade does: {spliced}");

    // A mute landing on the first block of another jump's splice.
    let jump = rig.transport(jump_to("a", JumpAt::Now));
    set_stem(&rig, "sp", "drums", None, true).blocking_recv().unwrap().expect("set_stem accepted");
    let mut ana = rig.engine.phone_audio("ana");
    let down = rig.render(8);
    accepted(jump);
    let house = channel(&down, 2, 0);
    let ear = ear_left(&packets(&mut ana, 8));
    let bound = (spliced + 0.5 / 480.0) * 1.01;
    let zero = house.iter().position(|y| *y == 0.0).expect("the mute reaches silence");
    assert!((478..=481).contains(&zero), "the house ramps down over its full 10 ms on a splice: {zero} frames");
    assert!(house[zero..].iter().all(|y| *y == 0.0), "muted, the house is exactly silence");
    let step = worst_step(&house);
    assert!(step <= bound, "the house never steps more than the splice and the ramp: {step} > {bound}");
    // Ana's ear goes through her mix's limiter, whose look-ahead holds it a little longer: its own step and its
    // silence are what the ear shows of the same ramp.
    let zero = ear.iter().position(|y| *y == 0.0).expect("the ear reaches silence");
    assert!(zero <= 481 + BLOCK, "the ear is silent once its 10 ms ramp is over: {zero} frames");
    assert!(ear[zero..].iter().all(|y| *y == 0.0), "muted, the ear is exactly silence");
    let step = worst_step(&ear);
    assert!(step <= bound + 2.0 * LSB, "the ear never steps more than the splice and the ramp: {step} > {bound}");

    // An un-mute landing on the first block of another jump's splice.
    let jump = rig.transport(jump_to("b", JumpAt::Now));
    set_stem(&rig, "sp", "drums", Some(0.0), false).blocking_recv().unwrap().expect("set_stem accepted");
    let up = rig.render(100);
    accepted(jump);
    let house = channel(&up, 2, 0);
    let (frames, step) = ramp(&house, 0.5);
    assert!((11_996..=12_000).contains(&frames), "the un-mute ramps up over its full 250 ms: {frames} frames");
    let bound = (spliced + 0.5 / 12_000.0) * 1.01;
    assert!(step <= bound, "the house never steps more than the splice and the ramp: {step} > {bound}");
    let ear = ear_left(&packets(&mut ana, 100));
    let step = worst_step(&ear);
    assert!(step <= bound + 2.0 * LSB, "the ear never steps more than the splice and the ramp: {step} > {bound}");
    let last = &house[house.len() - BLOCK..];
    assert!(last.iter().all(|x| (*x - 0.5).abs() < 1e-6), "back at its level: {}", last[0]);
    rig.shutdown();
}

#[test]
fn keep_stems_while_the_song_plays_never_leaves_a_gap() {
    // `tracks.keep_stems` writes the live levels into the song and its pages stay: the song that plays goes on
    // without a hole (CORE-API 11, 2026-11-30).
    let (lib, s) = two_stem_song("stem-keep");
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s.clone()], vec![]), lib, 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "ts");
    rig.render(300);
    accepted(cue);
    accepted(play);
    rig.render(300);
    set_stem(&rig, "ts", "drums", Some(-3.0), false).blocking_recv().unwrap().expect("set_stem accepted");
    rig.render(40);
    // The same song with the level the engineer kept: a save, so a new catalog.
    let mut kept = s;
    kept.stems[0].default_db = -3.0;
    rig.ok(EngineCommand::SetCatalog(catalog(vec![kept], vec![])));
    let out = channel(&rig.render(800), 2, 0);
    let want = 0.1 * 10f32.powf(-3.0 / 20.0);
    let lowest = out.iter().fold(1.0f32, |m, x| m.min(x.abs()));
    assert!(out.iter().all(|x| (*x - want).abs() < 1e-6), "the song never leaves its level (lowest {lowest})");
    // The server then lets the live levels go, because the song holds them: nothing moves.
    rig.ok(EngineCommand::ClearStemLevels { song_id: "ts".into() });
    let out = channel(&rig.render(200), 2, 0);
    let lowest = out.iter().fold(1.0f32, |m, x| m.min(x.abs()));
    assert!(out.iter().all(|x| (*x - want).abs() < 1e-6), "the kept level plays on (lowest {lowest})");
    rig.shutdown();
}

#[test]
fn no_device_output_gets_a_sample_past_full_scale_or_not_a_number_and_an_alert_names_the_stem_file_once() {
    // "broken" holds samples a float file can hold, beside "clean" in one group; "hot" is clean but turned up past full
    // scale (CORE-API 11, 2026-12-01).
    let lib = temp_dir("stem-bad-samples");
    let mut s = song(
        "bad",
        96_000,
        120.0,
        &[],
        vec![
            stem("clean", StemRole::Drums, Some("drums"), true, 2),
            stem("broken", StemRole::Drums, Some("drums"), true, 2),
            stem("hot", StemRole::Bass, Some("bass"), true, 2),
        ],
    );
    s.stems[2].default_db = 6.0;
    let bad = [(24_000, f32::NAN), (24_010, f32::INFINITY), (24_020, f32::NEG_INFINITY), (24_030, 1e30), (24_040, -1e30)];
    write_stem(&lib, &s, "clean", |_, _| 0.05);
    write_stem(&lib, &s, "broken", |f, _| bad.iter().find(|(at, _)| *at == f).map_or(0.0, |(_, x)| *x));
    write_stem(&lib, &s, "hot", |f, _| if f % 200 < 100 { 0.9 } else { -0.9 });
    let outputs = vec![
        output(1, true, OutputKind::House, "grp:drums"),
        output(3, true, OutputKind::House, "grp:bass"),
        output(5, true, OutputKind::Monitor, "mix:ana"),
    ];
    let ana = mix(&[("grp:drums", 0.0), ("grp:bass", 0.0)], 0.0);
    let st = state(patch(vec![], outputs, 0.0), &[("ana", ana, safety(-6.0, 500))]);
    let mut rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 6, no_input());
    for _ in 0..2 {
        let (cue, play) = cue_and_play(&rig, "bad");
        let out = rig.render(400);
        accepted(cue);
        accepted(play);
        let drums = channel(&out, 6, 0);
        assert!(out.iter().all(|x| x.abs() <= 1.0), "every output is a number, at most full scale");
        for (i, x) in drums.iter().enumerate() {
            match bad.iter().find(|(at, _)| *at == i) {
                // Not a number: silence in that stem, and the other one plays on.
                Some((_, x0)) if x0.is_nan() => assert_eq!(*x, 0.05, "at {i}"),
                Some((_, x0)) => assert!(x.signum() == x0.signum() && x.abs() > 0.9, "held at full scale at {i}: {x}"),
                None => assert_eq!(*x, 0.05, "at {i}"),
            }
        }
        let hot = channel(&out, 6, 2);
        assert_eq!((hot[1_000], hot[1_100]), (1.0, -1.0), "turned up past full scale: held there");
        let ear = channel(&out, 6, 4);
        assert!(peak(&ear) <= CEILING_6 * 1.01, "ana's ceiling: {}", peak(&ear));
        let stop = rig.transport(TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
        rig.render(100);
        accepted(stop);
    }
    let alerts = alerts_now(&mut rig.events);
    assert!(matches!(&alerts[..], [one] if one.contains("broken.wav")), "{alerts:?}");
    rig.shutdown();
}

#[test]
fn a_bad_device_input_sample_is_silence_or_held_at_4_and_the_reverb_and_every_ear_play_on() {
    // One sample of live input 1 that a float driver can hand over (CORE-API 11, 2026-12-01). The reverb return is on
    // house output 1 and in ana's phone; ben hears the input itself at -30 dB on monitor output 2.
    let mut wrong = Vec::new();
    for (bad, held) in [(f32::NAN, 0.0f32), (f32::INFINITY, 4.0), (f32::NEG_INFINITY, 4.0), (1.0e30, 4.0), (-5.0, 4.0)] {
        let outs = vec![output(1, false, OutputKind::House, "fx:reverb"), output(2, false, OutputKind::Monitor, "mix:ben")];
        let (ana, ben) = (mix(&[("fx:reverb", 0.0)], 0.0), mix(&[("in:1", -30.0)], 0.0));
        let safe = safety(-6.0, 500);
        let mut st = state(patch(vec![input(1, false)], outs, 0.0), &[("ana", ana, safe), ("ben", ben, safe)]);
        st.fx_sends.insert(1, FxSends { reverb: Some(0.0), delay: None });
        let at = 600 * BLOCK + 77;
        let live = Box::new(move |f, _| if f == at { bad } else { sine(f, 375.0, 0.1) });
        let rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("bad-input"), 1, 2, live);
        let mut ana = rig.engine.phone_audio("ana");
        rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
        let before = rig.render(600);
        let phone_before = level(&packets(&mut ana, 600)[500..]);
        let house_before = rms(&channel(&before, 2, 0)[500 * BLOCK..]);
        let after = rig.render(850);
        let heard = packets(&mut ana, 850);
        let phone_after = level(&heard[750..]);
        let house_after = rms(&channel(&after, 2, 0)[750 * BLOCK..]);
        let near = |a: f32, b: f32| a.is_finite() && (0.5..=2.0).contains(&(a / b));
        if !near(house_after, house_before) || !near(phone_after, phone_before) {
            wrong.push(format!("{bad:e}: 2 s later the reverb on the house {house_before} -> {house_after}, in the phone {phone_before} -> {phone_after}"));
        }
        let ear = peak(&channel(&after, 2, 1)[..4 * BLOCK]);
        // The send, and a mono source's share of each side (a mono output is the average of the sides).
        let want = held.max(0.1) * 10f32.powf(-30.0 / 20.0) * std::f32::consts::FRAC_1_SQRT_2;
        if (ear / want - 1.0).abs() > 0.1 {
            wrong.push(format!("{bad:e}: ben's ear peaks at {ear} around it, not {want}"));
        }
        rig.shutdown();
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `two_stem_song` playing, the drums (a constant 0.1) alone on house output 1-2: the rig, its library and the song.
fn playing_two_stems(name: &str) -> (Rig, std::path::PathBuf, Song) {
    let (lib, s) = two_stem_song(name);
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s.clone()], vec![]), lib.clone(), 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "ts");
    rig.render(300);
    accepted(cue);
    accepted(play);
    (rig, lib, s)
}

/// The drums' level on the house, past every stem ramp (250 ms at most).
fn drums_level(rig: &Rig) -> f32 {
    rig.render(110);
    let side = channel(&rig.render(10), 2, 0);
    assert!(side.iter().all(|x| (*x - side[0]).abs() < 1e-6), "the drums settled: {} to {}", side[0], side[side.len() - 1]);
    side[0]
}

fn set_drums(rig: &Rig, db: Db, mute: bool) {
    set_stem(rig, "ts", "drums", db, mute).blocking_recv().unwrap().expect("set_stem accepted");
}

/// The drums play at 0.1 times `db`, or not at all.
fn at_level(rig: &Rig, db: Option<f32>, what: &str) {
    let (level, want) = (drums_level(rig), db.map_or(0.0, |db| 0.1 * 10f32.powf(db / 20.0)));
    assert!((level - want).abs() < 1e-5, "{what}: {level}, not {want}");
}

#[test]
fn a_kept_mute_stays_muted_and_live_levels_go_on_working_after_keep() {
    // The server's order (`tracks.keep_stems`): the song as saved, then its live levels let go.
    let (rig, _, s) = playing_two_stems("stem-keep-mute");
    set_drums(&rig, Some(0.0), true);
    at_level(&rig, None, "muted");
    let mut kept = s;
    kept.stems[0].mute = true;
    rig.ok(EngineCommand::SetCatalog(catalog(vec![kept], vec![])));
    at_level(&rig, None, "the save keeps it muted");
    rig.ok(EngineCommand::ClearStemLevels { song_id: "ts".into() });
    at_level(&rig, None, "the song holds the mute now");
    set_drums(&rig, Some(-6.0), false);
    at_level(&rig, Some(-6.0), "a live level after Keep");
    set_drums(&rig, Some(-6.0), true);
    at_level(&rig, None, "a live mute after Keep");
    rig.ok(EngineCommand::ClearStemLevels { song_id: "ts".into() });
    at_level(&rig, None, "reset goes back to the kept mute");
    rig.shutdown();
}

#[test]
fn a_live_level_and_mute_work_after_any_save_of_the_playing_song() {
    // A save holds the audio the song started with; the live levels go on over it.
    let (rig, lib, mut s) = playing_two_stems("stem-save-live");
    s.title = "renamed".into();
    rig.ok(EngineCommand::SetCatalog(catalog(vec![s.clone()], vec![])));
    set_drums(&rig, Some(0.0), true);
    at_level(&rig, None, "a live mute after a title change");
    set_drums(&rig, Some(-6.0), false);
    at_level(&rig, Some(-6.0), "a live level after a title change");
    rig.ok(EngineCommand::ClearStemLevels { song_id: "ts".into() });
    at_level(&rig, Some(0.0), "reset: the song's own level");

    // A save of a lower level: the ears stay until the next play, and a reset never goes above what is saved.
    s.stems[0].default_db = -12.0;
    rig.ok(EngineCommand::SetCatalog(catalog(vec![s.clone()], vec![])));
    at_level(&rig, Some(0.0), "a save never moves the song that plays");
    set_drums(&rig, Some(-20.0), true);
    at_level(&rig, None, "a live mute after a level save");
    rig.ok(EngineCommand::ClearStemLevels { song_id: "ts".into() });
    at_level(&rig, Some(-12.0), "reset: the saved level, never the louder one it started at");

    // A re-import brings new audio: the held take takes a live mute too, and a save under it leaves it muted.
    reimport_stem(&lib, &s, "drums", 0.3, 4_800);
    rig.ok(EngineCommand::SetCatalog(catalog(vec![s.clone()], vec![])));
    set_drums(&rig, Some(0.0), true);
    at_level(&rig, None, "a live mute on the held take");
    s.title = "renamed again".into();
    rig.ok(EngineCommand::SetCatalog(catalog(vec![s], vec![])));
    at_level(&rig, None, "still muted after the next save");
    rig.shutdown();
}

#[test]
fn a_stem_put_back_to_its_own_level_follows_the_next_save() {
    // A stem set to the level its song has is no live level any more (the server drops it from `stem_levels` and never
    // clears it): a mute saved after that is there at the next play.
    let (rig, _, mut s) = playing_two_stems("stem-own-again");
    set_drums(&rig, Some(-20.0), false);
    set_drums(&rig, Some(0.0), false);
    at_level(&rig, Some(0.0), "back at its own level");
    s.stems[0].mute = true;
    rig.ok(EngineCommand::SetCatalog(catalog(vec![s.clone()], vec![])));
    let replay = || {
        let stop = rig.transport(TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
        rig.render(100);
        accepted(stop);
        let (cue, play) = cue_and_play(&rig, "ts");
        let out = channel(&rig.render(100), 2, 0);
        accepted(cue);
        accepted(play);
        peak(&out)
    };
    assert_eq!(replay(), 0.0, "the saved mute at the next play");

    // A level saved while the song plays, set by hand: it is heard at once.
    (s.stems[0].default_db, s.stems[0].mute) = (-6.0, false);
    rig.ok(EngineCommand::SetCatalog(catalog(vec![s], vec![])));
    at_level(&rig, None, "a save never moves the song that plays");
    set_drums(&rig, Some(-6.0), false);
    at_level(&rig, Some(-6.0), "the saved level, set live");
    rig.shutdown();
}

#[test]
fn a_save_of_the_ready_song_while_the_click_runs_plays_at_its_saved_levels() {
    // Only the click runs: no audio of the ready song is held, so a mute saved now is there at the first sample.
    let (lib, s) = two_stem_song("stem-click-save");
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s.clone()], vec![setlist("set", "ts", 0)]), lib, 0, 2, no_input());
    let select = rig.transport(TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None }));
    let click = rig.transport(TransportCmd::Click(TransportClick { on: true, bpm: Some(240.0), beats: Some(4) }));
    rig.render(20);
    accepted(select);
    accepted(click);
    let mut saved = s;
    saved.stems[0].mute = true;
    rig.ok(EngineCommand::SetCatalog(catalog(vec![saved], vec![setlist("set", "ts", 0)])));
    rig.render(20);
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    let out = rig.render(1000);
    accepted(play);
    assert_ne!(rig.engine.transport().state, TransportState::Click, "the song started");
    assert_eq!(peak(&channel(&out, 2, 0)), 0.0, "the saved mute holds from the first sample");
    rig.shutdown();
}

#[test]
fn a_songs_live_stem_level_is_forgotten_by_clear_stem_levels() {
    // The server drops a song's live levels when it stops being the playing, ready or next one and tells the engine
    // (review wave 1, finding 2): the song returns at its own level, audibly.
    let lib = temp_dir("stem-forget");
    let s = song("fg", 480_000, 120.0, &[], vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |_, _| 0.5);
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "fg");
    rig.render(300);
    accepted(cue);
    accepted(play);
    rig.render(300);
    set_stem(&rig, "fg", "drums", Some(-20.0), false).blocking_recv().unwrap().expect("set_stem accepted");
    rig.render(40);
    let low = channel(&rig.render(10), 2, 0);
    let want = 0.5 * 10f32.powf(-20.0 / 20.0);
    assert!(low.iter().all(|x| (*x - want).abs() < 1e-6), "the live level plays: {}", low[10]);

    rig.ok(EngineCommand::ClearStemLevels { song_id: "fg".into() });
    // A level up ramps over 250 ms (CORE-API 11): read past it.
    let back = channel(&rig.render(120), 2, 0);
    let settled = &back[110 * BLOCK..];
    assert!(settled.iter().all(|x| (*x - 0.5).abs() < 1e-6), "the song's own level again: {}", settled[0]);
    rig.shutdown();
}

#[test]
fn a_stem_past_the_songs_64_channels_plays_at_its_saved_level_and_answers_out_of_range() {
    // 33 stereo stems: 31 fill the page's 62 channels, two are premixed into their group's rest bus (the last two
    // channels) at their saved level (CORE-API 11, 2026-11-30).
    let lib = temp_dir("stem-wide");
    let stems: Vec<Stem> = (0..33)
        .map(|i| {
            let mut t = stem(&format!("s{i}"), StemRole::Drums, Some("drums"), true, 2);
            t.default_db = if i == 31 { -6.0 } else { 0.0 };
            t
        })
        .collect();
    let s = song("wide", 96_000, 120.0, &[], stems);
    for i in 0..33 {
        let level = if i == 31 { 0.4 } else { 0.0 };
        write_stem(&lib, &s, &format!("s{i}"), move |_, _| level);
    }
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "wide");
    rig.render(300);
    accepted(cue);
    accepted(play);
    rig.render(100);
    let out = channel(&rig.render(20), 2, 0);
    let want = 0.4 * 10f32.powf(-6.0 / 20.0);
    assert!(out.iter().all(|x| (*x - want).abs() < 1e-6), "the overflow plays at its saved level: {}", out[10]);
    let inside = set_stem(&rig, "wide", "s0", Some(-3.0), false).blocking_recv().unwrap();
    assert!(inside.is_ok(), "a stem inside the page's channels can be set");
    let outside = set_stem(&rig, "wide", "s31", Some(0.0), false).blocking_recv().unwrap();
    assert!(matches!(outside, Err(ref r) if r.code == ErrorCode::OutOfRange), "a premixed stem answers out_of_range: {outside:?}");
    rig.shutdown();
}

#[test]
fn every_stem_plays_when_a_song_names_more_than_20_buses() {
    // 11 groups, each with a house stem (0.1) and an ears-only stem (0.05): 22 buses, past the 20 the engine used to
    // keep (review wave 1, finding 4). Nothing is lost: the last group's house and its ears both carry their stems.
    let lib = temp_dir("many-buses");
    let mut stems = Vec::new();
    for i in 0..11 {
        let group = Some(format!("g{i}"));
        stems.push(stem(&format!("h{i}"), StemRole::Drums, group.as_deref(), true, 2));
        stems.push(stem(&format!("e{i}"), StemRole::Bass, group.as_deref(), false, 2));
    }
    let s = song("mb", 96_000, 120.0, &[], stems);
    for i in 0..11 {
        write_stem(&lib, &s, &format!("h{i}"), |_, _| 0.1);
        write_stem(&lib, &s, &format!("e{i}"), |_, _| 0.05);
    }
    let outputs = vec![
        output(1, true, OutputKind::House, "grp:g10"),
        output(3, false, OutputKind::Monitor, "mix:ana"),
    ];
    let mut st = state(patch(vec![], outputs, 0.0), &[("ana", mix(&[("grp:g10", 0.0)], 0.0), safety(0.0, 500))]);
    for i in 0..11 {
        st.group_levels.insert(format!("g{i}"), Some(0.0));
    }
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 4, no_input());
    let (cue, play) = cue_and_play(&rig, "mb");
    rig.render(300);
    accepted(cue);
    accepted(play);
    let out = rig.render(300);
    let house = channel(&out, 4, 0);
    let settled = &house[250 * BLOCK..];
    assert!(settled.iter().all(|x| (*x - 0.1).abs() < 1e-6), "the last group's house carries its stem: {}", settled[0]);
    let ears = channel(&out, 4, 2);
    let settled = &ears[250 * BLOCK..];
    assert!(settled.iter().all(|x| (*x - 0.15).abs() < 1e-4), "its ears carry both stems: {}", settled[0]);
    rig.shutdown();
}

#[test]
fn a_soloed_stem_is_on_the_listen_output_only_and_never_in_a_mix() {
    // `solo.set {source: "stem:<id>"}`: that stem, before its level, on the listen bus only (CORE-API 11, 2026-11-30).
    let (lib, s) = two_stem_song("stem-solo");
    let outputs = vec![
        output(1, true, OutputKind::House, "grp:drums"),
        output(3, true, OutputKind::Monitor, "mix:ana"),
        output(5, true, OutputKind::Listen, "solo"),
    ];
    let m = mix(&[("grp:drums", 0.0)], 0.0);
    let st = state(patch(vec![], outputs, 0.0), &[("ana", m, safety(0.0, 500))]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 6, no_input());
    let (cue, play) = cue_and_play(&rig, "ts");
    rig.render(300);
    accepted(cue);
    accepted(play);
    rig.render(300);
    set_stem(&rig, "ts", "drums", Some(-6.0), false).blocking_recv().unwrap().expect("set_stem accepted");
    rig.render(40);
    let before = rig.render(20);
    assert!(channel(&before, 6, 4).iter().all(|x| *x == 0.0), "the listen bus is silent until something is soloed");
    let mix_before = channel(&before, 6, 2);
    let solo = SoloSet { source: "stem:drums".parse().unwrap(), musician_id: None, on: true };
    rig.ok(EngineCommand::Solo(solo));
    let after = rig.render(20);
    let listen = channel(&after, 6, 4);
    // The listen bus's limiter has a look-ahead: read past it.
    let settled = &listen[2 * BLOCK..];
    assert!(settled.iter().all(|x| (*x - 0.1).abs() < 1e-4), "the listen bus carries the stem before its level: {}", settled[0]);
    let mix_after = channel(&after, 6, 2);
    let (a, b) = (peak(&mix_before), peak(&mix_after));
    assert!((a - b).abs() < 1e-6, "ana's mix is untouched by the solo: {a} -> {b}");
    let house = channel(&after, 6, 0);
    let want = 0.1 * 10f32.powf(-6.0 / 20.0);
    assert!(house.iter().all(|x| (*x - want).abs() < 1e-6), "the house is untouched: {}", house[10]);
    rig.shutdown();
}

/// Two 4 s songs of constant drums (a 500 Hz sine and a 1000 Hz one) with a click in the first, a crossfade between
/// them, on a stereo house output and in one musician's ear (CORE-API 11, 2026-11-30).
fn crossfade_rig(name: &str, kind: Transition, drums: f32, click: f32) -> (Rig, wl_audio::ReplyRx, wl_audio::ReplyRx) {
    let lib = temp_dir(name);
    let sections = [("all", SectionKind::Verse, 0, 192_000)];
    let a = song(
        "aa",
        192_000,
        120.0,
        &sections,
        vec![stem("drums", StemRole::Drums, Some("drums"), true, 2), stem("click", StemRole::Click, None, false, 1)],
    );
    let b = song("bb", 192_000, 120.0, &sections, vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &a, "drums", |f, _| sine(f, 500.0, drums));
    write_stem(&lib, &a, "click", |_, _| click);
    write_stem(&lib, &b, "drums", |f, _| sine(f, 1000.0, drums));
    let item = |id: &str, song_id: &str, transition| SetlistItem {
        id: id.into(),
        song_id: song_id.into(),
        count_in_bars: 0,
        start_section: None,
        transition,
        transition_ms: Some(1_000),
        end_section: None,
        arrangement_id: None,
        notes: String::new(),
    };
    let items = vec![item("i1", "aa", kind), item("i2", "bb", Transition::Stop)];
    let list = Setlist { schema: 2, id: "set".into(), name: "set".into(), items };
    let p = patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0);
    let m = mix(&[("grp:drums", 0.0), ("click", 0.0)], 0.0);
    let st = state(p, &[("ana", m, safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![a, b], vec![list]), lib, 0, 2, no_input());
    let select =
        rig.transport(TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None }));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    (rig, select, play)
}

/// The transition of `crossfade_rig`: a 1 s (48000 sample) crossfade from the bar line at 96000 to 144000.
const TRANSITION: std::ops::Range<usize> = 96_000..144_000;

#[test]
fn two_constant_songs_crossfade_with_equal_power_and_one_click_in_the_ear() {
    let (rig, select, play) = crossfade_rig("crossfade", Transition::Crossfade, 0.2, 0.2);
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let out = rig.render(1_300);
    accepted(select);
    accepted(play);
    let ears = packets(&mut ana, 1_300);
    // The two songs' levels sum to one constant power all the way across: an equal-power crossfade keeps the rms
    // flat (a linear one would dip 3 dB in the middle), and a page that was not loaded would show as a hole.
    let left = channel(&out, 2, 0);
    let steady = 0.2 / std::f32::consts::SQRT_2;
    let mut levels = Vec::new();
    // Windows of 32 blocks (4096 samples) make the two sines' rms steady to about a percent.
    for start in (TRANSITION.start..TRANSITION.end - 4_096).step_by(2_048) {
        let value = rms(&left[start..start + 4_096]);
        assert!((value - steady).abs() < steady * 0.05, "at {start}: {value} vs {steady}");
        levels.push(value);
    }
    let (low, high) = levels.iter().fold((f32::MAX, 0.0f32), |(l, h), v| (l.min(*v), h.max(*v)));
    assert!(high / low < 1.05, "one constant power across the crossfade: {low}..{high}");
    // No packet carries the discontinuity flag: the phones' stream goes on (CORE-API 6).
    assert!(ears.iter().all(|(h, _)| h.flags & FLAG_DISCONTINUITY == 0), "a song start or a transition is no resync");
    // One click: the first song's click goes silent over 50 ms and the ear is the drums alone from then on.
    let before = rms(&ears[600].1);
    assert!(before > steady * 1.2, "the first song's click is in the ear before the transition: {before}");
    let after: Vec<f32> = ears[(TRANSITION.start + 2_400 + BLOCK) / BLOCK..TRANSITION.end / BLOCK]
        .iter()
        .flat_map(|(_, s)| s.clone())
        .collect();
    let ear = rms(&after);
    let house: Vec<f32> = left[TRANSITION.start + 2_400 + BLOCK..TRANSITION.end].to_vec();
    assert!((ear - rms(&house)).abs() < 0.02, "the ear is the drums alone after 50 ms: {ear} vs {}", rms(&house));
    rig.shutdown();
}

#[test]
fn a_hot_stem_at_plus_10_db_stays_under_the_musicians_ceiling() {
    // +10 dB on a hot stem goes through the mix's limiter at the musician's ceiling like everything else (CORE-API 8
    // and 11, 2026-11-30).
    let lib = temp_dir("stem-hot");
    let s = song("hot", 480_000, 120.0, &[], vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |_, _| 0.5);
    let st = state(patch(vec![], vec![], 0.0), &[("ana", mix(&[("grp:drums", 0.0)], 0.0), safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 1, no_input());
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let (cue, play) = cue_and_play(&rig, "hot");
    rig.render(300);
    accepted(cue);
    accepted(play);
    rig.render(300);
    let mut ana = rig.engine.phone_audio("ana");
    set_stem(&rig, "hot", "drums", Some(10.0), false).blocking_recv().unwrap().expect("set_stem accepted");
    rig.render(80);
    let ears = packets(&mut ana, 80);
    let loudest = peak(&ears.iter().flat_map(|(_, s)| s.clone()).collect::<Vec<f32>>());
    assert!(loudest <= CEILING_6 * 1.01, "the ear holds the ceiling: {loudest}");
    assert!(loudest > 0.4, "the limiter works, the stem is there: {loudest}");
    rig.shutdown();
}

#[test]
fn click_and_guide_stay_out_of_the_house_sum_when_their_levels_move() {
    // The house sum is the groups: click and guide are in none, whatever their level (CORE-API 4 and 11).
    let lib = temp_dir("stem-click");
    let stems = vec![
        stem("click", StemRole::Click, None, false, 1),
        stem("guide", StemRole::Guide, None, false, 1),
        stem("drums", StemRole::Drums, Some("drums"), true, 2),
    ];
    let s = song("cg", 480_000, 120.0, &[], stems);
    write_stem(&lib, &s, "click", |_, _| 0.25);
    write_stem(&lib, &s, "guide", |_, _| 0.5);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    let outputs = vec![output(1, true, OutputKind::House, "house")];
    let m = mix(&[("click", 0.0), ("guide", 0.0), ("grp:drums", 0.0)], 0.0);
    let st = state(patch(vec![], outputs, 0.0), &[("ana", m, safety(0.0, 500))]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "cg");
    rig.render(300);
    accepted(cue);
    accepted(play);
    rig.render(300);
    set_stem(&rig, "cg", "click", Some(10.0), false).blocking_recv().unwrap().expect("set_stem accepted");
    set_stem(&rig, "cg", "guide", None, true).blocking_recv().unwrap().expect("set_stem accepted");
    let out = channel(&rig.render(40), 2, 0);
    assert!(out.iter().all(|x| (*x - 0.1).abs() < 1e-6), "the house sum is the drums only: {}", out[10]);
    rig.shutdown();
}

#[test]
fn two_songs_of_25_stereo_stems_alternate_with_no_gap_on_the_null_device() {
    // 50 channels each: every stem is set one by one, and the auto next finds its pages loaded (CORE-API 11,
    // 2026-11-30).
    let lib = temp_dir("stem-auto");
    let wide = |id: &str, level: f32| {
        let stems: Vec<Stem> = (0..25).map(|i| stem(&format!("s{i}"), StemRole::Keys, Some("keys"), true, 2)).collect();
        let s = song(id, 96_000, 120.0, &[], stems);
        for i in 0..25 {
            write_stem(&lib, &s, &format!("s{i}"), move |_, _| level);
        }
        s
    };
    let (a, b) = (wide("wa", 0.02), wide("wb", 0.04));
    let mut list = setlist("set", "wa", 0);
    list.items.push(SetlistItem {
        id: "i2".into(),
        song_id: "wb".into(),
        count_in_bars: 0,
        start_section: None,
        transition: Transition::AutoNext,
        transition_ms: None,
        end_section: None,
        arrangement_id: None,
        notes: String::new(),
    });
    list.items[0].transition = Transition::AutoNext;
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:keys")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![a, b], vec![list]), lib, 0, 2, no_input());
    let select = SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None };
    let select = rig.transport(TransportCmd::Select(select));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    let out = channel(&rig.render(1900), 2, 0);
    accepted(select);
    accepted(play);
    // 25 stems of 0.02: 0.5 a sample in song a, 1.0 in song b, two songs of 2 s each; no page is missing.
    let stretch = &out[2_000..190_000];
    let silent = stretch.iter().filter(|x| **x == 0.0).count();
    assert_eq!(silent, 0, "{silent} samples of the two songs are silence");
    let a = &out[2_000..95_000];
    assert!(a.iter().all(|x| (*x - 0.5).abs() < 0.01), "song a plays at its 25 stems: {}", a[0]);
    let b = &out[98_000..190_000];
    assert!(b.iter().all(|x| (*x - 1.0).abs() < 0.01), "song b plays after the auto next: {}", b[0]);
    rig.shutdown();
}

#[test]
fn a_song_with_several_stems_pans_and_levels_sounds_as_the_sums_they_hold() {
    // The level and pan law of every stem, as the engine mixed them before phase 4 (CORE-API 11): the hand sums
    // below are what a song of four stems must add up to.
    let lib = temp_dir("stem-sum");
    let mut a = stem("stereo", StemRole::Drums, Some("drums"), true, 2);
    a.default_db = 0.0;
    let mut b = stem("stereo-left", StemRole::Bass, Some("drums"), true, 2);
    b.pan = -1.0;
    b.default_db = -6.0;
    let mut c = stem("mono-centre", StemRole::Keys, Some("drums"), true, 1);
    c.default_db = 0.0;
    let mut d = stem("mono-left", StemRole::Keys, Some("drums"), true, 1);
    d.pan = -1.0;
    let s = song("sum", 480_000, 120.0, &[], vec![a, b, c, d]);
    write_stem(&lib, &s, "stereo", |_, ch| if ch == 0 { 0.1 } else { -0.15 });
    write_stem(&lib, &s, "stereo-left", |_, _| 0.2);
    write_stem(&lib, &s, "mono-centre", |_, _| 0.25);
    write_stem(&lib, &s, "mono-left", |_, _| 0.15);
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s], vec![]), lib, 0, 2, no_input());
    let (cue, play) = cue_and_play(&rig, "sum");
    rig.render(300);
    accepted(cue);
    accepted(play);
    let out = rig.render(100);
    // left: 0.1 + 0.2 * 0.5011872 + 0.25 * 0.70710678 + 0.15; right: -0.15 + 0 + 0.25 * 0.70710678 + 0.
    let want = [0.527_014, 0.026_776_7];
    for (ch, want) in want.iter().enumerate() {
        let side = channel(&out, 2, ch);
        let worst = side.iter().fold(0.0f32, |m, x| m.max((x - want).abs()));
        assert!(worst < 1e-4, "channel {} is the sum of the stems' pans and levels: off by {worst}", ch + 1);
    }
    rig.shutdown();
}

#[test]
fn an_overlap_of_two_hot_songs_holds_the_ceiling() {
    // Both songs at 0.4: 0.8 together, over the musician's -6 dB ceiling.
    let (rig, select, play) = crossfade_rig("overlap", Transition::Overlap, 0.4, 0.0);
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let _ = rig.render(1_300);
    accepted(select);
    accepted(play);
    let ears = packets(&mut ana, 1_300);
    let overlap: Vec<f32> = ears[TRANSITION.start / BLOCK..TRANSITION.end / BLOCK]
        .iter()
        .flat_map(|(_, s)| s.clone())
        .collect();
    assert!(peak(&overlap) <= CEILING_6 + LSB, "the ear holds its ceiling on an overlap: {}", peak(&overlap));
    assert!(peak(&overlap) > CEILING_6 * 0.85, "and the two songs are hot under it: {}", peak(&overlap));
    rig.shutdown();
}

/// The crossfade rig of `transition_stems_rig`: the transition starts at this sample.
const OUT_START: usize = 96_000;
/// The block the outgoing song's stem is muted in: 102_400.
const OUT_MUTE: usize = 102_400;
/// The block it is un-muted in: 108_800.
const OUT_UNMUTE: usize = 108_800;

/// Two 4 s songs of constant drums (0.5) with a 1 s crossfade, each on its own group and house output: 1-2 is the
/// outgoing song's stem (`out`), 3-4 the incoming one's (`in`) (CORE-API 11, 2026-11-30).
fn transition_stems_rig(name: &str) -> (Rig, wl_audio::ReplyRx, wl_audio::ReplyRx) {
    let lib = temp_dir(name);
    let sections = [("all", SectionKind::Verse, 0, 192_000)];
    let a = song("aa", 192_000, 120.0, &sections, vec![stem("out", StemRole::Drums, Some("a"), true, 2)]);
    let b = song("bb", 192_000, 120.0, &sections, vec![stem("in", StemRole::Drums, Some("b"), true, 2)]);
    write_stem(&lib, &a, "out", |_, _| 0.5);
    write_stem(&lib, &b, "in", |_, _| 0.5);
    let item = |id: &str, song_id: &str, transition| SetlistItem {
        id: id.into(),
        song_id: song_id.into(),
        count_in_bars: 0,
        start_section: None,
        transition,
        transition_ms: Some(1_000),
        end_section: None,
        arrangement_id: None,
        notes: String::new(),
    };
    let items = vec![item("i1", "aa", Transition::Crossfade), item("i2", "bb", Transition::Stop)];
    let list = Setlist { schema: 2, id: "set".into(), name: "set".into(), items };
    let outputs = vec![
        output(1, true, OutputKind::House, "grp:a"),
        output(3, true, OutputKind::House, "grp:b"),
    ];
    let rig = Rig::new(state(patch(vec![], outputs, 0.0), &[]), catalog(vec![a, b], vec![list]), lib, 0, 4, no_input());
    let select =
        rig.transport(TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None }));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    (rig, select, play)
}

#[test]
fn a_muted_outgoing_stem_ramps_under_the_crossfade_and_the_playing_song_stems_are_untouched() {
    // CORE-API 11 (2026-11-30): a stem of the song on its way out takes its own 10 ms and 250 ms ramps wherever the
    // transition has it, the two gains multiply without a step, nothing of the incoming song moves, and the stem
    // meters show the playing song's stems, never the outgoing one's.
    let (plain, select, play) = transition_stems_rig("transition-plain");
    let (muted, m_select, m_play) = transition_stems_rig("transition-mute");
    let mut ev = plain.events.resubscribe();
    let mut lead = plain.render(800);
    let mut in_lead = muted.render(800);
    accepted(select);
    accepted(play);
    accepted(m_select);
    accepted(m_play);
    assert_eq!(lead.len(), OUT_MUTE * 4, "800 blocks of 4 outputs");
    // In the crossfade, the block holds both songs: the meters are the playing (incoming) song's.
    let m = last_meters(&mut ev);
    let names: Vec<&str> = m.stems.keys().map(String::as_str).collect();
    assert_eq!(names, ["in"], "the stem meters are the playing song's, not the outgoing one's");

    // The same blocks of the muted rig, now with the outgoing song's stem muted where the crossfade holds it.
    set_stem(&muted, "aa", "out", None, true).blocking_recv().unwrap().expect("set_stem accepted");
    in_lead.extend(muted.render(50));
    lead.extend(plain.render(50));
    set_stem(&muted, "aa", "out", Some(0.0), false).blocking_recv().unwrap().expect("set_stem accepted");
    in_lead.extend(muted.render(200));
    lead.extend(plain.render(200));
    assert_eq!(in_lead.len(), lead.len(), "both rigs rendered the same blocks");

    // The incoming song's stem is untouched, sample for sample, by the mute of the other song's.
    assert_eq!(channel(&in_lead, 4, 2), channel(&lead, 4, 2), "the incoming song's stem never moves");
    let out: Vec<f32> = channel(&in_lead, 4, 0);
    let plain_out: Vec<f32> = channel(&lead, 4, 0);
    assert!(plain_out[OUT_MUTE..].iter().all(|x| *x != 0.0), "the outgoing song plays through the crossfade");
    // Muted, exactly silence within its 10 ms ramp, until the un-mute.
    let zero = out[OUT_MUTE..].iter().position(|x| *x == 0.0).expect("the mute reaches silence") + OUT_MUTE;
    assert!((OUT_MUTE + 478..=OUT_MUTE + 481).contains(&zero), "the outgoing stem ramps down over 10 ms: {zero}");
    assert!(out[zero..OUT_UNMUTE].iter().all(|x| *x == 0.0), "muted, the outgoing stem is exactly silence");
    // The ramps and the transition multiply: no step beyond the transition's own and the ramp's own.
    let own = worst_step(&plain_out[OUT_START..]);
    let bound = own + 0.5 / 480.0;
    let step = worst_step(&out[OUT_MUTE..OUT_MUTE + 600]);
    assert!(step <= bound * 1.01, "the mute ramps under the transition without a step: {step} > {bound}");
    let bound = own + 0.5 / 12_000.0;
    let step = worst_step(&out[OUT_UNMUTE..OUT_UNMUTE + 12_100]);
    assert!(step <= bound * 1.01, "the un-mute rises under the transition without a step: {step} > {bound}");
    // Back at the transition's own gain, sample for sample, once its 250 ms are over.
    let back = OUT_UNMUTE + 12_001;
    let worst = out[back..].iter().zip(&plain_out[back..]).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
    assert!(worst < 1e-5, "the un-mute lands exactly on the transition's gain: off by {worst}");
    plain.shutdown();
    muted.shutdown();
}

#[test]
fn an_outgoing_song_left_behind_plays_on_through_a_save_and_a_delete() {
    // aa (10 s of 0.5) crossfades over 5 s, 192000 .. 432000, into bb, the last row, which ends after 0.5 s: from 216000
    // on nothing else plays, or only the click does, and aa falls on its own curve.
    for with_click in [false, true] {
        let lib = temp_dir("leftover");
        let drums = |id: &str, length| {
            let sections = [("all", SectionKind::Verse, 0, length)];
            song(id, length, 120.0, &sections, vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)])
        };
        let (other, aa, bb) = (drums("00", 480_000), drums("aa", 480_000), drums("bb", 24_000));
        write_stem(&lib, &other, "drums", |_, _| 0.9);
        write_stem(&lib, &aa, "drums", |_, _| 0.5);
        write_stem(&lib, &bb, "drums", |_, _| 0.5);
        // The save puts a second stem in aa, so its pages are not the ones that play.
        let mut saved = aa.clone();
        saved.stems.push(stem("bass", StemRole::Bass, Some("bass"), true, 2));
        write_stem(&lib, &saved, "bass", |_, _| 0.0);
        let item = |id: &str, song_id: &str, transition| SetlistItem {
            id: id.into(),
            song_id: song_id.into(),
            count_in_bars: 0,
            start_section: None,
            transition,
            transition_ms: Some(5_000),
            end_section: None,
            arrangement_id: None,
            notes: String::new(),
        };
        let items = vec![item("i1", "aa", Transition::Crossfade), item("i2", "bb", Transition::Stop)];
        let list = Setlist { schema: 2, id: "set".into(), name: "set".into(), items };
        let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0), &[]);
        let rig = Rig::new(st, catalog(vec![aa, bb.clone()], vec![list.clone()]), lib, 0, 2, no_input());
        let first = SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None };
        let select = rig.transport(TransportCmd::Select(first));
        let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
        let mut out = channel(&rig.render(1_700), 2, 0); // to 217600
        accepted(select);
        accepted(play);
        assert_eq!(rig.engine.transport().state, TransportState::Stopped);
        if with_click {
            let click = rig.transport(TransportCmd::Click(TransportClick { on: true, bpm: Some(120.0), beats: Some(4) }));
            out.extend(channel(&rig.render(10), 2, 0));
            accepted(click);
            assert_eq!(rig.engine.transport().state, TransportState::Click);
        }
        rig.ok(EngineCommand::SetCatalog(catalog(vec![saved.clone(), bb.clone()], vec![list.clone()])));
        out.extend(channel(&rig.render(200), 2, 0));
        // aa is deleted, and a loud song that sorts first takes its key.
        rig.ok(EngineCommand::SetCatalog(catalog(vec![other, bb], vec![list])));
        out.extend(channel(&rig.render(1_600), 2, 0));
        assert!(out.len() > 440_000);
        for at in 217_000..out.len() {
            let p = ((at - 192_000) as f32 / 240_000.0).min(1.0);
            let want = 0.5 * (p * std::f32::consts::FRAC_PI_2).cos();
            assert!((out[at] - want).abs() < 2e-3, "click {with_click}, {at}: {} vs {want}", out[at]);
        }
        rig.shutdown();
    }
}

// ---- the pad (CORE-API 11, 2026-11-30) ----

/// A pad sound of `seconds` long per key, on a stereo house output 1 and (with `ears`) in ana's phone mix, which
/// hears the `pads` group at 0 dB.
fn pad_rig(name: &str, keys: &[(&str, f64, f32)], seconds: f32, ears: bool) -> Rig {
    let lib = temp_dir(name);
    let frames = (seconds * RATE as f32) as usize;
    for (key, freq, amp) in keys {
        write_pad(&lib, "warm", key, 1, frames, |f, _| sine(f, *freq, *amp));
    }
    let outputs = vec![output(1, true, OutputKind::House, "grp:pads")];
    let st = if ears {
        let m = mix(&[("grp:pads", 0.0)], 0.0);
        state(patch(vec![], outputs, 0.0), &[("ana", m, safety(-6.0, 500))])
    } else {
        state(patch(vec![], outputs, 0.0), &[])
    };
    Rig::new(st, catalog(vec![], vec![]), lib, 0, 2, no_input())
}

/// The pad's key and problem as the engine pushes them.
fn pad_live(rx: &mut broadcast::Receiver<EngineEvent>) -> (Option<String>, Option<String>) {
    let live = wait_event(rx, 20, |e| match e {
        EngineEvent::Pad(live) => Some(live.clone()),
        _ => None,
    });
    (live.now_key, live.problem)
}

/// The pad's problem, once its file was read.
fn pad_problem(rx: &mut broadcast::Receiver<EngineEvent>) -> String {
    wait_event(rx, 20, |e| match e {
        EngineEvent::Pad(live) => live.problem.clone(),
        _ => None,
    })
}

#[test]
fn the_pad_fades_in_over_its_fade_ms_with_no_step() {
    // A 12 s file: its first 2 s are the loop's crossfade, so unity is measured after them (3 to 4 s).
    let rig = pad_rig("pad-fade", &[("C", 200.0, 0.5)], 12.0, false);
    rig.ok(set_pad(true, "warm", "C", 0.0, 500));
    let out = rig.render(2000); // 5.3 s
    let side = channel(&out, 2, 0);
    let first = peak(&side[..480]);
    let settled = peak(&side[144_000..192_000]);
    assert!(settled > 0.4, "the pad plays: {settled}");
    assert!(first < 0.2 * settled, "the pad fades in, it does not start at once: {first} then {settled}");
    let step = max_step(&side);
    assert!(step < 0.05, "an on fade makes no step: {step}");
    assert!(db(settled / 0.5).abs() < 1.0, "at 0 dB the pad plays its file at unity: {}", db(settled / 0.5));
    rig.shutdown();
}

#[test]
fn a_key_change_crossfades_with_constant_power() {
    let rig = pad_rig("pad-cross", &[("C", 200.0, 0.5), ("G", 300.0, 0.5)], 8.0, false);
    rig.ok(set_pad(true, "warm", "C", 0.0, 500));
    rig.render(250); // 667 ms: the fade-in is done
    rig.ok(set_pad(true, "warm", "G", 0.0, 500));
    let out = rig.render(210); // 560 ms: the whole crossfade of 500 ms
    let side = channel(&out, 2, 0);
    let windows = window_rms(&side, 2400, 2400, 25_200); // 50 ms windows, 50..500 ms into it
    let mean = windows.iter().sum::<f32>() / windows.len() as f32;
    for (i, w) in windows.iter().enumerate() {
        assert!(db(w / mean).abs() < 0.5, "window {i} of the crossfade: {} dB off the rest", db(w / mean));
    }
    assert!(mean > 0.2, "the crossfade plays: {mean}");
    rig.shutdown();
}

#[test]
fn the_loop_point_has_no_step_and_no_dip() {
    // 8 s of a 100 Hz sine at 48 kHz: the first 2 s (the tail the loop crossfades in) meet the last 2 s exactly, so a
    // seamless loop neither steps nor dips (CORE-API 11, 2026-11-30).
    let rig = pad_rig("pad-loop", &[("C", 100.0, 0.5)], 8.0, false);
    rig.ok(set_pad(true, "warm", "C", 0.0, 500));
    let out = rig.render(3000); // 8 s: the loop point is at 6 s
    let side = channel(&out, 2, 0);
    // The loop's 2 s crossfade is the file's first 2 s, so the level to compare with is taken after it.
    let reference = rms(&side[96_000..192_000]);
    let windows = window_rms(&side, 2400, 96_000, 384_000);
    for (i, w) in windows.iter().enumerate() {
        assert!(db(w / reference) > -1.0, "window {i} dips: {} dB", db(w / reference));
    }
    let step = max_step(&side);
    assert!(step < 0.02, "the loop point makes no step: {step}");
    rig.shutdown();
}

#[test]
fn stop_does_not_stop_the_pad() {
    let lib = temp_dir("pad-stop");
    write_pad(&lib, "warm", "C", 1, 8 * RATE, |f, _| sine(f, 200.0, 0.5));
    let s = song("s", 480_000, 120.0, &[], vec![stem("drums", StemRole::Drums, Some("drums"), true, 1)]);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    let outputs = vec![output(1, true, OutputKind::House, "grp:pads"), output(3, true, OutputKind::House, "grp:drums")];
    let st = state(patch(vec![], outputs, 0.0), &[]);
    let rig = Rig::new(st, catalog(vec![s], vec![setlist("set", "s", 0)]), lib, 0, 4, no_input());
    rig.ok(set_pad(true, "warm", "C", 0.0, 500));
    let (cue, play) = cue_and_play(&rig, "s");
    let mut out = rig.render(300);
    accepted(cue);
    accepted(play);
    out.extend(rig.render(200));
    let stop = rig.transport(TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    out.extend(rig.render(200));
    accepted(stop);
    let pad = channel(&out, 4, 0);
    assert!(peak(&pad[26_000..]) > 0.4, "the pad plays on after the stop: {}", peak(&pad[26_000..]));
    // The stop lands at the audio thread's block and ramps 50 ms (the command queue costs a few pieces here).
    let drums = channel(&out, 4, 2);
    assert!(peak(&drums[..49_000]) > 0.05, "the song played: {}", peak(&drums[..49_000]));
    assert!(peak(&drums[67_000..]) < 0.01, "the song stopped: {}", peak(&drums[67_000..]));
    rig.shutdown();
}

#[test]
fn fade_all_ears_silences_the_pad_in_a_phone_mix_and_the_house_keeps_it() {
    let rig = pad_rig("pad-fade-all", &[("C", 200.0, 0.5)], 8.0, true);
    let mut phone = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.ok(set_pad(true, "warm", "C", 0.0, 500));
    let out = rig.render(300);
    assert!(peak(&channel(&out, 2, 0)[36_000..]) > 0.4, "the pad is in the house");
    let ears = packets(&mut phone, 300);
    let heard: Vec<f32> = ears[200..].iter().flat_map(|(_, s)| s.clone()).collect();
    assert!(peak(&heard) > 0.1, "the pad is in the phone's mix: {}", peak(&heard));
    rig.ok(EngineCommand::FadeAllEars);
    let out = rig.render(450); // the fade is 1000 ms
    // Packet 376 starts at 48128 samples: after the fade and the limiter's look-ahead.
    let ears = packets(&mut phone, 450);
    let after: Vec<f32> = ears[376..].iter().flat_map(|(_, s)| s.clone()).collect();
    assert!(peak(&after) < 1e-3, "fade all ears silences the pad in the ears: {}", peak(&after));
    assert!(peak(&channel(&out, 2, 0)[10_000..]) > 0.4, "the house keeps the pad");
    rig.shutdown();
}

#[test]
fn a_group_mute_silences_the_pad_in_the_house_and_not_in_the_ear() {
    let rig = pad_rig("pad-mute", &[("C", 200.0, 0.5)], 8.0, true);
    let mut phone = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.ok(set_pad(true, "warm", "C", 0.0, 500));
    rig.render(300);
    packets(&mut phone, 300);
    rig.ok(EngineCommand::SetGroupMute(GroupMute { group: "pads".into(), on: true }));
    let out = rig.render(20);
    let house = channel(&out, 2, 0);
    assert!(peak(&house[1280..]) < 1e-4, "the muted pads group is silent in the house: {}", peak(&house[1280..]));
    let ears = packets(&mut phone, 20);
    let heard: Vec<f32> = ears[10..].iter().flat_map(|(_, s)| s.clone()).collect();
    assert!(peak(&heard) > 0.1, "the ears keep the pad: {}", peak(&heard));
    rig.shutdown();
}

#[test]
fn a_missing_key_file_is_silence_and_a_problem() {
    let mut rig = pad_rig("pad-missing", &[("C", 200.0, 0.5)], 8.0, false);
    rig.ok(set_pad(true, "warm", "G", 0.0, 500));
    let (now_key, _) = pad_live(&mut rig.events);
    assert_eq!(now_key.as_deref(), Some("G"), "the key is the one asked for");
    let problem = pad_problem(&mut rig.events);
    assert!(problem.contains("G.wav"), "the problem names the file: {problem}");
    let out = rig.render(100);
    assert_eq!(peak(&channel(&out, 2, 0)), 0.0, "a missing key is silence");
    rig.shutdown();
}

#[test]
fn the_pad_comes_back_after_being_turned_off_and_on_again() {
    // Off ramps the pad out; the audio thread then gives its voices back, so on again hands the file over a second
    // time and it fades in from silence (CORE-API 11, 2026-11-30).
    let rig = pad_rig("pad-off-on", &[("C", 200.0, 0.5)], 12.0, false);
    rig.ok(set_pad(true, "warm", "C", 0.0, 500));
    let out = rig.render(250);
    assert!(peak(&channel(&out, 2, 0)[24_000..]) > 0.4, "the pad plays");
    rig.ok(set_pad(false, "warm", "C", 0.0, 500));
    let out = rig.render(400); // 1.07 s: the off fade is 500 ms
    let side = channel(&out, 2, 0);
    assert!(peak(&side[48_000..]) < 1e-4, "off fades it out: {}", peak(&side[48_000..]));
    rig.ok(set_pad(true, "warm", "C", 0.0, 500));
    let out = rig.render(250);
    assert!(peak(&channel(&out, 2, 0)[24_000..]) > 0.4, "on again plays it from silence");
    let step = max_step(&channel(&out, 2, 0));
    assert!(step < 0.05, "the on fade makes no step: {step}");
    rig.shutdown();
}

#[test]
fn a_new_key_asked_during_the_off_fade_never_raises_the_old_one() {
    // D is a silent file and E has none, so all that is heard is C on its way out: half way through its 2 s off-fade the
    // pad comes on again with another key, and C only falls from there.
    for key in ["D", "E"] {
        let rig = pad_rig("pad-off-key", &[("C", 200.0, 0.5), ("D", 200.0, 0.0)], 12.0, false);
        rig.ok(set_pad(true, "warm", "C", 0.0, 2_000));
        rig.render(1_500); // 4 s: up
        rig.ok(set_pad(false, "warm", "C", 0.0, 2_000));
        rig.render(375); // 1 s
        rig.ok(set_pad(true, "warm", key, 0.0, 2_000));
        let side = channel(&rig.render(1_000), 2, 0);
        // Two periods of C to a window.
        let peaks: Vec<f32> = side.chunks(480).map(peak).collect();
        assert!(peaks[0] > 0.2, "{key}: C still sounds when the pad comes on again: {}", peaks[0]);
        for (i, w) in peaks.windows(2).enumerate() {
            assert!(w[1] <= w[0] + 1e-3, "{key}: C rises at {i}: {} -> {}", w[0], w[1]);
        }
        assert!(max_step(&side) < 0.05, "{key}: no step: {}", max_step(&side));
        assert!(peaks[peaks.len() - 1] < 1e-3, "{key}: C is gone: {}", peaks[peaks.len() - 1]);
        rig.shutdown();
    }
    // The key it was turned off with comes back up from where its fade was.
    let rig = pad_rig("pad-off-same", &[("C", 200.0, 0.5)], 12.0, false);
    rig.ok(set_pad(true, "warm", "C", 0.0, 2_000));
    rig.render(1_500);
    rig.ok(set_pad(false, "warm", "C", 0.0, 2_000));
    rig.render(375);
    rig.ok(set_pad(true, "warm", "C", 0.0, 2_000));
    let side = channel(&rig.render(1_000), 2, 0);
    assert!(max_step(&side) < 0.05, "no step: {}", max_step(&side));
    assert!(peak(&side[96_000..]) > 0.4, "up again: {}", peak(&side[96_000..]));
    rig.shutdown();
}

#[test]
fn a_bad_pad_file_is_a_problem_and_no_panic() {
    let lib = temp_dir("pad-bad");
    write_pad(&lib, "warm", "C", 1, 8 * RATE, |f, _| sine(f, 200.0, 0.5));
    write_bad_pad(&lib, "warm", "D");
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:pads")], 0.0), &[]);
    let mut rig = Rig::new(st, catalog(vec![], vec![]), lib, 0, 2, no_input());
    rig.ok(set_pad(true, "warm", "D", 0.0, 500));
    let problem = pad_problem(&mut rig.events);
    assert!(problem.contains("D.wav"), "the problem names the file: {problem}");
    let out = rig.render(100);
    assert_eq!(peak(&channel(&out, 2, 0)), 0.0, "an unreadable key is silence");
    rig.shutdown();
}

#[test]
fn a_pad_file_with_a_sample_that_is_not_a_number_is_refused() {
    for (key, bad) in [("C", f32::NAN), ("D", f32::INFINITY)] {
        let lib = temp_dir("pad-nan");
        write_pad(&lib, "warm", key, 1, 8 * RATE, |f, _| if f == 300_000 { bad } else { sine(f, 200.0, 0.5) });
        let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:pads")], 0.0), &[]);
        let mut rig = Rig::new(st, catalog(vec![], vec![]), lib, 0, 2, no_input());
        rig.ok(set_pad(true, "warm", key, 0.0, 500));
        let out = rig.render(2500); // past the sample at 6.25 s
        assert_eq!(peak(&channel(&out, 2, 0)), 0.0, "{bad} is not played");
        assert!(out.iter().all(|x| x.is_finite()), "nothing that is not a number leaves the engine");
        let problem = pad_problem(&mut rig.events);
        assert!(problem.contains(&format!("{key}.wav")), "the problem names the file: {problem}");
        rig.shutdown();
    }
}

#[test]
fn reading_a_pad_file_never_holds_up_a_command() {
    // A long file that fails on its last sample: its problem comes when the whole of it was read, and every command
    // sent meanwhile is answered before that.
    let lib = temp_dir("pad-long");
    write_pad(&lib, "warm", "C", 2, 60 * RATE, |f, _| sine(f, 200.0, 0.1));
    let path = lib.join("pads").join("warm").join("C.wav");
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(file.metadata().unwrap().len() - 8).unwrap();
    drop(file);
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:pads")], 0.0), &[]);
    let mut rig = Rig::new(st, catalog(vec![], vec![]), lib, 0, 2, no_input());
    rig.ok(set_pad(true, "warm", "C", 0.0, 500));
    rig.ok(EngineCommand::SetGroupMute(GroupMute { group: "pads".into(), on: true }));
    let mut read = false;
    while let Ok(e) = rig.events.try_recv() {
        read |= matches!(e, EngineEvent::Pad(live) if live.problem.is_some());
    }
    assert!(!read, "the commands were held up until the file was read");
    let problem = pad_problem(&mut rig.events);
    assert!(problem.contains("C.wav"), "the problem names the file: {problem}");
    rig.shutdown();
}

#[test]
fn the_ceiling_holds_with_a_hot_pad() {
    let lib = temp_dir("pad-ceiling");
    write_pad(&lib, "warm", "C", 1, 8 * RATE, |f, _| sine(f, 200.0, 1.0));
    let m = mix(&[("grp:pads", 10.0)], 0.0);
    let st = state(patch(vec![], vec![], 0.0), &[("ana", m, safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![], vec![]), lib, 0, 1, no_input());
    let mut phone = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.ok(set_pad(true, "warm", "C", 0.0, 500));
    rig.render(300);
    let ears = packets(&mut phone, 100);
    let heard: Vec<f32> = ears[50..].iter().flat_map(|(_, s)| s.clone()).collect();
    let loudest = peak(&heard);
    assert!(loudest > 0.3, "the pad is hot in the mix: {loudest}");
    assert!(loudest <= CEILING_6 * 1.001, "the ceiling holds: {loudest}");
    rig.shutdown();
}

#[test]
fn follow_takes_the_key_of_the_playing_song_and_keeps_the_last_one_without_a_key() {
    let lib = temp_dir("pad-follow");
    write_pad(&lib, "warm", "G", 1, 8 * RATE, |f, _| sine(f, 200.0, 0.5));
    write_pad(&lib, "warm", "Bb", 1, 8 * RATE, |f, _| sine(f, 300.0, 0.5));
    let drums = || vec![stem("drums", StemRole::Drums, Some("drums"), true, 1)];
    let mut a = song("a", 480_000, 120.0, &[], drums());
    a.key = Some("G".into());
    let mut b = song("b", 480_000, 120.0, &[], drums());
    b.key = None;
    let mut c = song("c", 480_000, 120.0, &[], drums());
    c.key = Some("Bbm".into());
    for s in [&a, &b, &c] {
        write_stem(&lib, s, "drums", |_, _| 0.0);
    }
    let st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:pads")], 0.0), &[]);
    let mut rig = Rig::new(st, catalog(vec![a, b, c], vec![]), lib, 0, 2, no_input());
    rig.ok(set_pad(true, "warm", "follow", 0.0, 500));

    for (song_id, want, keeps) in [("a", "G", None), ("b", "G", Some("G")), ("c", "Bb", None)] {
        // A transport command answers after a render: the cue lands, then the pad follows its song.
        let cue = rig.transport(TransportCmd::Cue(TransportCue { song_id: song_id.into(), from_section: None }));
        rig.render(20);
        accepted(cue);
        let (key, problem) = pad_live(&mut rig.events);
        assert_eq!(key.as_deref(), Some(want), "{song_id}: the key that follows");
        match keeps {
            None => assert!(problem.is_none(), "{song_id} has a key and its file plays: {problem:?}"),
            Some(last) => {
                let problem = problem.unwrap_or_else(|| panic!("{song_id}: a song without a key says so"));
                assert!(problem.contains(last), "{song_id}: the problem names {last}: {problem}");
            }
        }
        // 250 blocks: past the pad's 500 ms on-fade before the level is measured.
        let out = rig.render(250);
        assert!(peak(&channel(&out, 2, 0)[24_000..]) > 0.4, "{song_id}: the pad plays {want}");
    }
    rig.shutdown();
}

#[test]
fn the_pad_starts_off_even_when_the_saved_state_names_it() {
    // `on` is never saved (CORE-API 11, 2026-11-30): however full the saved pad is, a restart starts silent.
    let lib = temp_dir("pad-saved-on");
    write_pad(&lib, "warm", "C", 1, 8 * RATE, |f, _| sine(f, 200.0, 0.5));
    let mut st = state(patch(vec![], vec![output(1, true, OutputKind::House, "grp:pads")], 0.0), &[]);
    st.pad = PadSettings { pad_id: Some("warm".into()), key: "C".into(), db: Some(0.0), fade_ms: 500 };
    let rig = Rig::new(st, catalog(vec![], vec![]), lib, 0, 2, no_input());
    let out = rig.render(100);
    assert_eq!(peak(&channel(&out, 2, 0)), 0.0, "the pad starts silent");
    rig.ok(set_pad(true, "warm", "C", 0.0, 500));
    let out = rig.render(250);
    assert!(peak(&channel(&out, 2, 0)[24_000..]) > 0.4, "pad.set turns it on");
    rig.shutdown();
}

#[test]
fn during_a_transition_the_pad_takes_the_incoming_songs_key() {
    // Songs a (G) and b (Bb) crossfade over 1 s: while the two songs still play, the pad already follows b
    // (CORE-API 11, 2026-11-30).
    let lib = temp_dir("pad-follow-transition");
    write_pad(&lib, "warm", "G", 1, 8 * RATE, |f, _| sine(f, 200.0, 0.5));
    write_pad(&lib, "warm", "Bb", 1, 8 * RATE, |f, _| sine(f, 300.0, 0.5));
    let sections = [("all", SectionKind::Verse, 0, 192_000)];
    let mut a = song("a", 192_000, 120.0, &sections, vec![stem("d", StemRole::Drums, Some("drums"), true, 1)]);
    a.key = Some("G".into());
    let mut b = song("b", 192_000, 120.0, &sections, vec![stem("d", StemRole::Drums, Some("drums"), true, 1)]);
    b.key = Some("Bbm".into());
    for s in [&a, &b] {
        write_stem(&lib, s, "d", |_, _| 0.0);
    }
    let item = |id: &str, song_id: &str, transition| SetlistItem {
        id: id.into(),
        song_id: song_id.into(),
        count_in_bars: 0,
        start_section: None,
        transition,
        transition_ms: Some(1_000),
        end_section: None,
            arrangement_id: None,
        notes: String::new(),
    };
    let list =
        Setlist { schema: 2, id: "set".into(), name: "set".into(), items: vec![item("i1", "a", Transition::Crossfade), item("i2", "b", Transition::Stop)] };
    let outputs =
        vec![output(1, true, OutputKind::House, "grp:pads"), output(3, true, OutputKind::House, "grp:drums")];
    let rig = Rig::new(state(patch(vec![], outputs, 0.0), &[]), catalog(vec![a, b], vec![list]), lib, 0, 4, no_input());
    rig.ok(set_pad(true, "warm", "follow", 0.0, 500));
    let select = rig.transport(TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None }));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    // A transport command answers after a render: the cue lands, then the pad follows its song.
    rig.render(20);
    accepted(select);
    accepted(play);
    // Small chunks: the first Pad event that names Bb must land inside the crossfade's 1 s (it starts at
    // OUT_START = 96_000 and ends at 144_000, as in the transition rig above).
    let mut rx = rig.events.resubscribe();
    let mut flip = None;
    for chunks in 1..=1_000 {
        rig.render(5);
        while let Ok(e) = rx.try_recv() {
            if let EngineEvent::Pad(live) = &e {
                if live.now_key.as_deref() == Some("Bb") {
                    flip = Some(chunks * 5 * BLOCK);
                    break;
                }
            }
        }
        if flip.is_some() {
            break;
        }
    }
    let flip = flip.expect("the pad followed the incoming song");
    assert!(flip <= 144_000 + 4 * BLOCK, "the key changed during the transition, at sample {flip}");
    rig.shutdown();
}

#[test]
fn an_arrangement_splices_on_loaded_pages_with_the_same_level_at_the_house_and_in_an_ear() {
    // CORE-API 11, 2026-11-30 player phase 5: a block trimmed to the second bar of a section starts on a line that is
    // no section start, so its splice only lands on loaded pages when the reader keeps a head there. The stem's level
    // follows the bar, so a silent block can only be a page that was not loaded.
    let lib = temp_dir("arrangement");
    let sections = [
        ("a", SectionKind::Verse, 0, 96_000),
        ("b", SectionKind::Chorus, 96_000, 192_000),
        ("c", SectionKind::Bridge, 192_000, 288_000),
    ];
    let mut s = song("arr", 288_000, 240.0, &sections, vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |f, _| 0.1 + 0.05 * (f / 48_000) as f32);
    let block = |id: &str, section: &str, from_bar: Option<u32>| ArrangementBlock {
        id: id.into(),
        section_id: section.into(),
        from_bar,
        to_bar: None,
        early_beats: 0,
    };
    s.arrangements = vec![Arrangement {
        id: "order".into(),
        name: "order".into(),
        // a1 (bars a1, a2), b2 (b's second bar), a2 and c2 (c's second bar): 0.1 0.15, 0.25, 0.1 0.15, 0.35.
        blocks: vec![
            block("a1", "a", None),
            block("b2", "b", Some(2)),
            block("a2", "a", None),
            block("c2", "c", Some(2)),
        ],
    }];
    let list = Setlist {
        schema: 2,
        id: "set".into(),
        name: "set".into(),
        items: vec![SetlistItem {
            id: "i1".into(),
            song_id: "arr".into(),
            count_in_bars: 0,
            start_section: None,
            transition: Transition::Stop,
            transition_ms: None,
            end_section: None,
            arrangement_id: Some("order".into()),
            notes: String::new(),
        }],
    };
    let st = state(
        patch(vec![], vec![output(1, true, OutputKind::House, "grp:drums")], 0.0),
        &[("ana", mix(&[("grp:drums", 0.0)], 0.0), safety(-6.0, 500))],
    );
    let rig = Rig::new(st, catalog(vec![s], vec![list]), lib, 0, 2, no_input());
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    let select = SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None };
    let select = rig.transport(TransportCmd::Select(select));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    // The arrangement plays from the first block (288000 samples, 2250 blocks of 128).
    let mut out = rig.render(40);
    accepted(select);
    accepted(play);
    let mut ears = packets(&mut ana, 40);
    out.extend(rig.render(2_250));
    ears.extend(packets(&mut ana, 2_250));
    let house = channel(&out, 2, 0);
    // The level each stretch of arrangement time holds, bar by bar: a1 (0.1 then 0.15), b2 (0.25), a2 (0.1 then 0.15)
    // and c2 (0.35).
    let segments = [
        (0u64, 48_000u64, 0.1f32),
        (48_000, 96_000, 0.15),
        (96_000, 144_000, 0.25),
        (144_000, 192_000, 0.1),
        (192_000, 240_000, 0.15),
        (240_000, 288_000, 0.35),
    ];
    for (start, end, level) in segments {
        // A splice's crossfade takes 5 ms of the block's first samples; the block before it fades out over the same
        // 240 samples after its end.
        let spliced = matches!(start, 96_000 | 144_000 | 240_000);
        let from = start as usize + if spliced { 240 } else { 0 };
        let to = end as usize;
        let bad = house[from..to].iter().position(|x| (*x - level).abs() > 1e-6);
        let first_bad = bad.map(|i| (i + from, house[from + i]));
        assert!(bad.is_none(), "house {start}: expected {level}, first bad {first_bad:?}");
        // The ear hears the same; the phone's own fade-in covers its first 500 ms.
        let first_block = (from / BLOCK).max(if start == 0 { 188 } else { 4 });
        let heard: Vec<f32> =
            ears[first_block..to / BLOCK - 4].iter().flat_map(|(_, s)| s.clone()).collect();
        let heard = rms(&heard);
        assert!((heard - level).abs() < 0.02, "ear {start}: it hears {heard} instead of {level}");
    }
    // Every sample of the arrangement is non-zero: a page that was not loaded would play as silence, and two splices
    // land on a section's second bar (144000 and 240000), which is no section start.
    assert!(house[240..288_000].iter().all(|x| *x != 0.0), "a block played from a page that was not loaded");
    assert!(house[288_000..].iter().all(|x| *x == 0.0), "the arrangement's last block ends the item");
    rig.shutdown();
}

#[test]
fn a_report_ring_too_small_never_desynchronises_the_desk() {
    // The audio thread applies 200 selects in one block into a ring of two reports: most of them are lost. It sends
    // a snapshot for that block and the desk's mirror is rebuilt from it, so it is where the audio thread is, not
    // where the reports that happened to fit left it (CORE-API 11, 2026-11-30). The select it shows last carries the
    // queue id of the 201st accepted command: an id below that counts the lost reports.
    let lib = temp_dir("report-ring");
    let a = song("aa", 96_000, 120.0, &[("all", SectionKind::Verse, 0, 96_000)], vec![]);
    let mut list = setlist("set", "aa", 0);
    list.items = (1..=200)
        .map(|i| SetlistItem {
            id: format!("i{i}"),
            song_id: "aa".into(),
            count_in_bars: 0,
            start_section: None,
            transition: Transition::Stop,
            transition_ms: None,
            end_section: None,
            arrangement_id: None,
            notes: String::new(),
        })
        .collect();
    let rig = Rig::with_reports(state(patch(vec![], vec![], 0.0), &[]), catalog(vec![a], vec![list]), lib, 0, 1, no_input(), 2);
    let select = |index: u32| TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(index), item_id: None });
    let first = rig.transport(select(0));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    rig.engine.flush();
    rig.driver.render(1, &rig.next_input(1));
    accepted(first);
    accepted(play);
    for index in 0..200 {
        drop(rig.transport(select(index)));
    }
    // Every select is in the audio thread's queue, and none of them has been applied yet.
    rig.engine.flush();
    rig.driver.render(1, &rig.next_input(1));
    let desk = |info: &TransportInfo| match info.queue.first() {
        Some(QueueEntry::NextItem { id, item_id, .. }) => Some((*id, item_id.clone())),
        _ => None,
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while desk(&rig.engine.transport()) != Some((201, "i200".to_string())) {
        assert!(
            Instant::now() < deadline,
            "the desk shows {:?}, not the 201st command the audio thread applied",
            desk(&rig.engine.transport())
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    rig.shutdown();
}

// ---- spoken cues (CORE-API 11, 2026-11-30 player phase 5) ----

/// The cue song: 4/4 at 120 bpm from sample 0 (bar 96000), "verse" two bars then "chorus" two, so the last bar before a
/// jump to the chorus is 96000 .. 192000 and it lands at 192000. `drums` is a steady 0.1 in the `drums` group, which
/// the house carries; `guide` writes the song's 200 Hz guide (amp 0.5).
fn cue_song(guide: bool) -> Song {
    let mut stems = vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)];
    if guide {
        stems.push(stem("guide", StemRole::Guide, None, false, 1));
    }
    song(
        "cue",
        384_000,
        120.0,
        &[("verse", SectionKind::Verse, 0, 192_000), ("chorus", SectionKind::Chorus, 192_000, 384_000)],
        stems,
    )
}

/// The words these tests use, 0.3 s of 1000 Hz each: the guide is 200 Hz, so the two are told apart by crossings.
fn write_pack(library: &Path, pack: &str) {
    for word in ["intro", "verse", "chorus", "bridge", "outro"] {
        write_cue_word(library, pack, word, 0.3, |i| sine(i, 1000.0, 0.5));
    }
    for n in 1..=4 {
        write_cue_word(library, pack, &n.to_string(), 0.3, |i| sine(i, 1000.0, 0.5));
    }
}

/// A rig that plays the cue song: out 1 is ana's monitor (she hears the guide), out 2 a house output that carries
/// the guide without the server's confirm (the house guard keeps it silent), out 3 the house sum (the drums).
fn cue_rig(name: &str, guide: bool) -> Rig {
    cue_rig_with(name, guide, CueSettings::default())
}

/// `cue_rig` with the show's saved cues as `settings.set {player: {cues}}` would have left them.
fn cue_rig_with(name: &str, guide: bool, cues: CueSettings) -> Rig {
    let lib = temp_dir(name);
    let s = cue_song(guide);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    if guide {
        write_stem(&lib, &s, "guide", |f, _| sine(f, 200.0, 0.5));
    }
    write_pack(&lib, "pack");
    let outputs = vec![
        output(1, false, OutputKind::Monitor, "mix:ana"),
        output(2, false, OutputKind::House, "guide"),
        output(3, false, OutputKind::House, "house"),
    ];
    let ana = mix(&[("guide", 0.0)], 0.0);
    let mut st = state(patch(vec![], outputs, 0.0), &[("ana", ana, safety(-6.0, 500))]);
    st.player.cues = cues;
    Rig::new(st, catalog(vec![s], vec![setlist("set", "cue", 0)]), lib, 0, 3, no_input())
}

/// Plays the song and presses a jump to the chorus at the verse's end (song 192000, engine 192000: the song starts in
/// the first block). Answers what is rendered so far, so a caller's index into the whole output is an engine sample.
fn to_the_cue_bar(rig: &Rig) -> Vec<f32> {
    let select = SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None };
    let select = rig.transport(TransportCmd::Select(select));
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    let mut out = rig.render(1);
    accepted(select);
    accepted(play);
    let jump = TransportJump { section_id: Some("chorus".into()), block_id: None, at: JumpAt::SectionEnd };
    let jump = rig.transport(TransportCmd::Jump(jump));
    out.extend(rig.render(1));
    accepted(jump);
    out
}

/// The alerts the engine pushed that wait now: never waits for one that may not come.
fn alerts_now(rx: &mut broadcast::Receiver<EngineEvent>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(e) = rx.try_recv() {
        if let EngineEvent::Alert(a) = e {
            out.push(a.text);
        }
    }
    out
}

#[test]
fn the_last_bar_before_the_landing_says_the_word_and_the_numbers_in_the_guide() {
    let rig = cue_rig("cue-words", true);
    rig.ok(set_cues(true, Some("pack"), -6.0));
    let mut out = to_the_cue_bar(&rig);
    out.extend(rig.render(1600)); // past the landing at 192000
    let ear = channel(&out, 3, 0);
    // Up to the cue bar the guide plays.
    assert!(peak(&ear[24_000..96_000]) > 0.3, "the guide plays: {}", peak(&ear[24_000..96_000]));
    // The bar is the guide silenced, with the section's word on its first beat and the numbers on the ones after.
    for beat in [96_000usize, 120_000, 144_000, 168_000] {
        let word = &ear[beat + 2400..beat + 12_000];
        // At -6 dB a 0.5 word peaks at 0.25.
        assert!(peak(word) > 0.2, "a word on the beat {beat}: {}", peak(word));
        assert!(crossings(word) > 150, "the word is 1000 Hz, not the guide: {}", crossings(word));
    }
    // Between the words the guide is ducked to silence, and it comes back at the landing.
    for gap in [112_000usize, 136_000, 160_000] {
        let quiet = peak(&ear[gap..gap + 8000]);
        assert!(quiet < 1e-4, "the guide is ducked between the words: {quiet}");
    }
    let back = &ear[192_240..204_800];
    assert!(peak(back) > 0.3, "the guide comes back at the landing: {}", peak(back));
    assert!(crossings(back) < 200, "and it is the guide: {}", crossings(back));
    rig.shutdown();
}

#[test]
fn the_words_reach_no_house_output_and_no_house_sum() {
    let rig = cue_rig("cue-house", true);
    rig.ok(set_cues(true, Some("pack"), -6.0));
    let mut out = to_the_cue_bar(&rig);
    out.extend(rig.render(1600));
    // A house output that carries the guide is silent without the server's confirm (CORE-API 11, 2026-11-30).
    let guarded = channel(&out, 3, 1);
    assert!(guarded.iter().all(|x| *x == 0.0), "the guide's house guard holds: {}", peak(&guarded));
    // The house sum carries the drums and only the drums: not one sample of the cue bar is off the drums' own level.
    let house = channel(&out, 3, 2);
    let drums = house[95_999];
    assert!(drums > 0.1, "the drums play on the house: {drums}");
    let bar = &house[96_000..192_000];
    let off = bar.iter().position(|x| *x != drums);
    assert!(off.is_none(), "the cue is in the house sum: {:?}", off.map(|i| (96_000 + i, bar[i])));
    rig.shutdown();
}

#[test]
fn a_song_without_a_guide_stem_still_says_its_cue() {
    let rig = cue_rig("cue-no-guide", false);
    rig.ok(set_cues(true, Some("pack"), -6.0));
    let mut out = to_the_cue_bar(&rig);
    out.extend(rig.render(1600));
    let ear = channel(&out, 3, 0);
    assert_eq!(peak(&ear[..96_000]), 0.0, "no guide stem plays");
    let word = &ear[98_400..108_000];
    assert!(peak(word) > 0.2, "the word plays without a guide stem: {}", peak(word));
    assert!(crossings(word) > 150, "the word is 1000 Hz: {}", crossings(word));
    rig.shutdown();
}

#[test]
fn a_musician_who_has_muted_the_guide_hears_no_cue() {
    let lib = temp_dir("cue-mute");
    let s = cue_song(true);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    write_stem(&lib, &s, "guide", |f, _| sine(f, 200.0, 0.5));
    write_pack(&lib, "pack");
    let outputs =
        vec![output(1, false, OutputKind::Monitor, "mix:ana"), output(2, false, OutputKind::Monitor, "mix:ben")];
    let mut ana = mix(&[("guide", 0.0)], 0.0);
    ana.sends.values_mut().for_each(|s| s.mute = true);
    let ben = mix(&[("guide", 0.0)], 0.0);
    let st = state(patch(vec![], outputs, 0.0), &[("ana", ana, safety(-6.0, 500)), ("ben", ben, safety(-6.0, 500))]);
    let rig = Rig::new(st, catalog(vec![s], vec![setlist("set", "cue", 0)]), lib, 0, 2, no_input());
    rig.ok(set_cues(true, Some("pack"), -6.0));
    let mut out = to_the_cue_bar(&rig);
    out.extend(rig.render(1600));
    let muted = channel(&out, 2, 0);
    let heard = channel(&out, 2, 1);
    assert_eq!(peak(&muted[24_000..192_000]), 0.0, "ana muted the guide");
    // Ben hears the 1000 Hz word, not the 200 Hz guide it replaces (the muted phone would hear the guide's tone).
    let heard_word = &heard[102_000..108_000];
    assert!(peak(heard_word) > 0.2, "ben hears the cue: {}", peak(heard_word));
    assert!(crossings(heard_word) > 150, "and it is the word: {}", crossings(heard_word));
    rig.shutdown();
}

#[test]
fn changing_or_clearing_the_pack_mid_word_fades_the_word_that_plays() {
    // Every word of the two packs is a steady level, one positive and one negative: the word that plays when the pack
    // changes, or the cues go off, goes on in its own audio and is gone 50 ms later, without a step.
    for (name, change) in
        [("cue-pack-swap", set_cues(true, Some("other"), -6.0)), ("cue-pack-off", set_cues(false, None, -6.0))]
    {
        let lib = temp_dir(name);
        let s = cue_song(false);
        write_stem(&lib, &s, "drums", |_, _| 0.1);
        for (pack, level) in [("pack", 0.5), ("other", -0.5)] {
            for word in ["verse", "chorus", "1", "2", "3", "4"] {
                write_cue_word(&lib, pack, word, 0.3, |_| level);
            }
        }
        let outputs = vec![output(1, false, OutputKind::Monitor, "mix:ana")];
        let st = state(patch(vec![], outputs, 0.0), &[("ana", mix(&[("guide", 0.0)], 0.0), safety(-6.0, 500))]);
        let rig = Rig::new(st, catalog(vec![s], vec![setlist("set", "cue", 0)]), lib, 0, 1, no_input());
        rig.ok(set_cues(true, Some("pack"), -6.0));
        let mut out = to_the_cue_bar(&rig);
        // The word starts at 96000 and lasts 14400: 4000 samples into it.
        out.extend(rig.render(100_000 / BLOCK - 2));
        let at = out.len();
        assert!((out[at - 1] - 0.25).abs() < 0.01, "{name}: the word plays at -6 dB: {}", out[at - 1]);
        rig.ok(change);
        out.extend(rig.render(300));
        let after = &out[at - 1..at + 9_600];
        let step = max_step(after);
        assert!(step < 0.005, "{name}: the word fades without a step: {step}");
        assert!(after.iter().all(|x| *x > -1e-4), "{name}: not a sample of the other pack: {:?}", after.iter().copied().reduce(f32::min));
        assert!(peak(&after[2_900..]) < 1e-4, "{name}: gone after 50 ms: {}", peak(&after[2_900..]));
        rig.shutdown();
    }
}

#[test]
fn the_cue_level_is_the_words_gain() {
    // Two shows that differ only in the level: at -6 dB the word is half its file, at -26 dB a twentieth.
    let loud = cue_rig("cue-level-6", true);
    loud.ok(set_cues(true, Some("pack"), -6.0));
    let mut out = to_the_cue_bar(&loud);
    out.extend(loud.render(1000));
    let at_6 = peak(&channel(&out, 3, 0)[102_000..108_000]);
    loud.shutdown();
    let soft = cue_rig("cue-level-26", true);
    soft.ok(set_cues(true, Some("pack"), -26.0));
    let mut out = to_the_cue_bar(&soft);
    out.extend(soft.render(1000));
    let at_26 = peak(&channel(&out, 3, 0)[102_000..108_000]);
    soft.shutdown();
    assert!((at_6 - 0.25).abs() < 0.01, "at -6 dB the word plays half its file: {at_6}");
    let off = db(at_26 / at_6);
    assert!(off > -20.5 && off < -19.5, "the level is the words' gain: {off} dB against -6");
}

#[test]
fn cues_are_off_by_default_and_a_saved_on_starts_them() {
    // No pack chosen: the guide plays through the cue bar and nothing is said.
    let rig = cue_rig("cue-off", true);
    let mut out = to_the_cue_bar(&rig);
    out.extend(rig.render(1600));
    let ear = channel(&out, 3, 0);
    assert!(peak(&ear[98_400..192_000]) > 0.3, "the guide is not ducked: {}", peak(&ear[98_400..192_000]));
    assert!(crossings(&ear[98_400..108_000]) < 100, "no word is said: {}", crossings(&ear[98_400..108_000]));
    rig.shutdown();
    // A show that saved them on says them from the first landing, with no command (CORE-API 11, 2026-11-30).
    let saved = CueSettings { on: true, pack: Some("pack".into()), db: Some(-6.0) };
    let rig = cue_rig_with("cue-saved", true, saved);
    let mut out = to_the_cue_bar(&rig);
    out.extend(rig.render(1600));
    let ear = channel(&out, 3, 0);
    let word = &ear[98_400..108_000];
    assert!(peak(word) > 0.2, "the saved cues play at start: {}", peak(word));
    assert!(crossings(word) > 150, "the word is 1000 Hz: {}", crossings(word));
    rig.shutdown();
}

#[test]
fn a_missing_word_is_one_alert_and_says_nothing() {
    let lib = temp_dir("cue-no-word");
    let s = cue_song(true);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    write_stem(&lib, &s, "guide", |f, _| sine(f, 200.0, 0.5));
    // Every word but the chorus's.
    for word in ["intro", "verse", "bridge", "outro"] {
        write_cue_word(&lib, "pack", word, 0.3, |i| sine(i, 1000.0, 0.5));
    }
    let outputs = vec![output(1, false, OutputKind::Monitor, "mix:ana")];
    let ana = mix(&[("guide", 0.0)], 0.0);
    let st = state(patch(vec![], outputs, 0.0), &[("ana", ana, safety(-6.0, 500))]);
    let mut rig = Rig::new(st, catalog(vec![s], vec![setlist("set", "cue", 0)]), lib, 0, 1, no_input());
    rig.ok(set_cues(true, Some("pack"), -6.0));
    let text = wait_event(&mut rig.events, 20, |e| match e {
        EngineEvent::Alert(a) if a.text.contains("chorus") => Some(a.text.clone()),
        _ => None,
    });
    assert!(text.contains("says nothing"), "the alert names the word: {text}");
    // The same settings again say nothing new: one alert per word and pack.
    rig.ok(set_cues(true, Some("pack"), -6.0));
    let again = alerts_now(&mut rig.events);
    assert!(again.is_empty(), "a second alert: {again:?}");
    // The landing says nothing and the guide is not ducked.
    let mut out = to_the_cue_bar(&rig);
    out.extend(rig.render(1600));
    let ear = channel(&out, 1, 0);
    assert!(peak(&ear[98_400..192_000]) > 0.3, "the guide is not ducked: {}", peak(&ear[98_400..192_000]));
    assert!(crossings(&ear[98_400..108_000]) < 100, "no word is said: {}", crossings(&ear[98_400..108_000]));
    rig.shutdown();
}

#[test]
fn a_cue_word_with_a_sample_that_is_not_a_finite_number_is_one_alert_and_says_nothing() {
    for (name, bad) in [("cue-nan", f32::NAN), ("cue-inf", f32::INFINITY)] {
        let lib = temp_dir(name);
        let s = cue_song(true);
        write_stem(&lib, &s, "drums", |_, _| 0.1);
        write_stem(&lib, &s, "guide", |f, _| sine(f, 200.0, 0.5));
        write_pack(&lib, "pack");
        write_cue_word(&lib, "pack", "chorus", 0.3, |i| if i == 1_000 { bad } else { 0.5 });
        let outputs = vec![output(1, false, OutputKind::Monitor, "mix:ana")];
        let st = state(patch(vec![], outputs, 0.0), &[("ana", mix(&[("guide", 0.0)], 0.0), safety(-6.0, 500))]);
        let mut rig = Rig::new(st, catalog(vec![s], vec![setlist("set", "cue", 0)]), lib, 0, 1, no_input());
        rig.ok(set_cues(true, Some("pack"), -6.0));
        let text = wait_event(&mut rig.events, 5, |e| match e {
            EngineEvent::Alert(a) if a.text.contains("chorus.wav") => Some(a.text.clone()),
            _ => None,
        });
        assert!(text.contains("not a finite number"), "{text}");
        // No word is said over the guide where the chorus's would be.
        let mut out = to_the_cue_bar(&rig);
        out.extend(rig.render(1600));
        let ear = channel(&out, 1, 0);
        assert!(peak(&ear[98_400..110_000]) > 0.3, "{bad}: the guide is not ducked: {}", peak(&ear[98_400..110_000]));
        assert!(crossings(&ear[98_400..108_000]) < 100, "{bad}: no word is said: {}", crossings(&ear[98_400..108_000]));
        rig.shutdown();
    }
}

#[test]
fn a_missing_pack_turns_the_cues_off_with_one_alert() {
    let mut rig = cue_rig("cue-no-pack", true);
    rig.ok(set_cues(true, Some("nope"), 0.0));
    let text = wait_event(&mut rig.events, 20, |e| match e {
        EngineEvent::Alert(a) if a.text.contains("nope") => Some(a.text.clone()),
        _ => None,
    });
    assert!(text.contains("cues are off"), "the alert says the cues are off: {text}");
    rig.ok(set_cues(true, Some("nope"), 0.0));
    let again = alerts_now(&mut rig.events);
    assert!(again.is_empty(), "a second alert: {again:?}");
    let mut out = to_the_cue_bar(&rig);
    out.extend(rig.render(1600));
    let ear = channel(&out, 3, 0);
    assert!(peak(&ear[98_400..192_000]) > 0.3, "the guide is not ducked: {}", peak(&ear[98_400..192_000]));
    assert!(crossings(&ear[98_400..108_000]) < 100, "no word is said: {}", crossings(&ear[98_400..108_000]));
    rig.shutdown();
}

#[test]
fn a_setlist_item_whose_arrangement_is_gone_is_refused_with_one_warn_and_never_plays_the_recording() {
    // CORE-API 11, 2026-11-30 player phase 5: a hand-edited or older setlist file may name an arrangement its song
    // does not have, and the item would then play the whole recording with no error. `setlist.select` and `play` of
    // it answer not_found, and the desk hears one warn naming the item when the list is loaded.
    let lib = temp_dir("gone-arrangement");
    let sections = [("a", SectionKind::Verse, 0, 96_000), ("b", SectionKind::Chorus, 96_000, 192_000)];
    let s = song("arr", 192_000, 120.0, &sections, vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &s, "drums", |_, _| 0.1);
    let row = |id: &str, arrangement: Option<&str>| SetlistItem {
        id: id.into(),
        song_id: "arr".into(),
        count_in_bars: 0,
        start_section: None,
        transition: Transition::Stop,
        transition_ms: None,
        end_section: None,
        arrangement_id: arrangement.map(str::to_string),
        notes: String::new(),
    };
    let list = Setlist {
        schema: 2,
        id: "set".into(),
        name: "Sunday".into(),
        items: vec![row("i1", None), row("i2", Some("gone"))],
    };
    let outputs = vec![output(1, false, OutputKind::House, "grp:drums")];
    let rig = Rig::new(state(patch(vec![], outputs, 0.0), &[]), catalog(vec![s], vec![list]), lib, 0, 1, no_input());
    let mut rx = rig.events.resubscribe();
    // Selecting the broken item is refused, and the answer says which item names which arrangement.
    let select = |index: u32| SetlistSelect { setlist_id: "set".into(), index: Some(index), item_id: None };
    let broken = rig.transport(TransportCmd::Select(select(1)));
    rig.render(4);
    let e = broken.blocking_recv().expect("engine answers").expect_err("refused");
    assert_eq!(e.code, ErrorCode::NotFound, "{}", e.message);
    assert!(e.message.contains("i2") && e.message.contains("gone"), "{}", e.message);
    // One warn for it, as the list is loaded.
    let mut warns: Vec<String> = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let EngineEvent::Alert(a) = event {
            if a.level == AlertLevel::Warn {
                warns.push(a.text);
            }
        }
    }
    assert_eq!(warns.len(), 1, "one warn: {warns:?}");
    assert!(warns[0].contains("i2") && warns[0].contains("gone"), "{}", warns[0]);
    // A good item selects and `next` moves onto the broken one; play of that one is refused and nothing plays.
    let good = rig.transport(TransportCmd::Select(select(0)));
    let next = rig.transport(TransportCmd::Next);
    rig.render(8);
    accepted(good);
    accepted(next);
    let play = rig.transport(TransportCmd::Play(TransportPlay::default()));
    let out = rig.render(20);
    let e = play.blocking_recv().expect("engine answers").expect_err("refused");
    assert_eq!(e.code, ErrorCode::NotFound, "{}", e.message);
    assert!(e.message.contains("i2"), "{}", e.message);
    assert_eq!(rig.engine.transport().state, TransportState::Stopped, "the recording never started");
    assert!(out.iter().all(|x| *x == 0.0), "nothing of the song played");
    // One warn, not one per try.
    let again = rig.transport(TransportCmd::Select(select(1)));
    rig.render(4);
    again.blocking_recv().expect("engine answers").expect_err("refused");
    let mut more = 0;
    while let Ok(event) = rx.try_recv() {
        if let EngineEvent::Alert(a) = event {
            if a.level == AlertLevel::Warn {
                more += 1;
            }
        }
    }
    assert_eq!(more, 0, "the same item warned again");
    rig.shutdown();
}

// ---- the Windows default device (CORE-API 11, 2026-11-30) ----

/// A rig whose patch names the Windows default device, and the engine runs on `endpoint`.
fn windows_rig(name: &str, endpoint: Option<&str>) -> Rig {
    let mut p = patch(vec![input(1, false)], vec![], 8.0);
    p.device = windows_default();
    let st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500))]);
    Rig::on_windows_default(st, catalog(vec![], vec![]), temp_dir(name), 1, 1, Box::new(|f, _| sine(f, 375.0, 0.1)), endpoint)
}

#[test]
fn the_windows_default_opens_the_endpoint_that_is_the_default_now_and_names_it() {
    let rig = windows_rig("win-default-open", Some("Speakers A"));
    let status = rig.engine.device();
    assert!(status.ok, "{status:?}");
    assert_eq!(status.opened.as_deref(), Some("Speakers A"), "the endpoint that runs");
    assert_eq!(status.message, None);
    assert_eq!(rig.engine.selected_device(), Some(windows_default()), "the patch keeps the Windows default");
    // It runs: the device renders, and the patch is not rewritten to the endpoint's name.
    rig.render(8);
    assert_eq!(rig.engine.selected_device(), Some(windows_default()));
    rig.shutdown();
}

#[test]
fn a_change_of_the_windows_default_while_it_runs_changes_nothing() {
    let rig = windows_rig("win-default-moves", Some("Speakers A"));
    let starts = rig.driver.starts();
    rig.render(8);
    rig.driver.set_default_endpoint(Some("Speakers B"));
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(rig.driver.starts(), starts, "nothing reopens the device");
    let status = rig.engine.device();
    assert!(status.ok);
    assert_eq!(status.opened.as_deref(), Some("Speakers A"), "it stays on the endpoint it opened");
    rig.render(8);
    rig.shutdown();
}

#[test]
fn a_lost_endpoint_is_retried_and_never_the_windows_default_that_took_its_place() {
    let mut rig = windows_rig("win-default-lost", Some("Speakers A"));
    rig.render(8);
    let click = rig.transport(TransportCmd::Click(TransportClick { on: true, bpm: Some(120.0), beats: Some(4) }));
    rig.render(4);
    accepted(click);
    assert_eq!(rig.engine.transport().state, TransportState::Click, "the click runs");
    let starts = rig.driver.starts();

    // The endpoint is gone, and Windows now has another default output.
    rig.driver.fail_probe("Speakers A");
    rig.driver.set_default_endpoint(Some("Speakers B"));
    rig.driver.lose_device();
    let alert = wait_event(&mut rig.events, 5, |e| match e {
        EngineEvent::Alert(a) if a.level == AlertLevel::Danger => Some(a.text.clone()),
        _ => None,
    });
    assert!(alert.starts_with("audio device lost: Speakers A (the Windows default when it was chosen) is gone"), "{alert}");
    assert!(alert.ends_with("choose a device on the Inputs page"), "{alert}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while rig.engine.transport().state != TransportState::Stopped {
        assert!(Instant::now() < deadline, "the transport stops after a device loss");
        std::thread::sleep(Duration::from_millis(5));
    }

    // The 2 s retry asks for that same endpoint, and never for the new default.
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(rig.driver.starts(), starts, "the new default is never opened");
    let status = rig.engine.device();
    assert_eq!((status.ok, status.reason), (false, Some(DeviceErrorReason::OpenFailed)));
    assert!(status.message.as_ref().is_some_and(|m| m.contains("Speakers A")), "{status:?}");
    assert_eq!(status.opened, None);
    rig.shutdown();
}

#[test]
fn the_same_endpoint_coming_back_is_reopened_through_safe_start() {
    let mut rig = windows_rig("win-default-back", Some("Speakers A"));
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.render(300);
    let steady = level(&packets(&mut ana, 300)[290..]);

    rig.driver.fail_probe("Speakers A");
    rig.driver.set_default_endpoint(Some("Speakers B"));
    rig.driver.lose_device();

    rig.driver.pass_probe();
    rig.driver.restore_device();
    let status = wait_event(&mut rig.events, 6, |e| match e {
        EngineEvent::Device { status, .. } if status.ok => Some(status.clone()),
        _ => None,
    });
    assert_eq!(status.opened.as_deref(), Some("Speakers A"), "the same endpoint came back");
    rig.render(8);
    let mut back = Vec::new();
    while back.len() < 8 {
        let next = packets(&mut ana, 1).remove(0);
        if back.is_empty() && next.0.flags & FLAG_SILENCE != 0 {
            continue;
        }
        back.push(next);
    }
    let start = db(level(&back[2..4]) / steady);
    assert!((-21.5..=-18.5).contains(&start), "reopened through safe start: {start:.2} dB");
    rig.shutdown();
}

#[test]
fn a_select_of_the_windows_default_after_a_loss_opens_the_new_default() {
    let rig = windows_rig("win-default-reselect", Some("Speakers A"));
    rig.render(8);
    rig.driver.fail_probe("Speakers A");
    rig.driver.set_default_endpoint(Some("Speakers B"));
    rig.driver.lose_device();
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(rig.engine.device().ok, false, "the endpoint it opened is gone");

    rig.driver.restore_device();
    rig.ok(EngineCommand::SelectDevice(windows_default()));
    let status = rig.engine.device();
    assert!(status.ok, "{status:?}");
    assert_eq!(status.opened.as_deref(), Some("Speakers B"), "a select finds the default anew");
    assert_eq!(rig.engine.selected_device(), Some(windows_default()));
    rig.render(8);
    rig.shutdown();
}

#[test]
fn before_anything_has_opened_each_retry_finds_the_windows_default_anew() {
    let mut rig = windows_rig("win-default-never", None);
    let status = rig.engine.device();
    assert_eq!((status.ok, status.reason), (false, Some(DeviceErrorReason::OpenFailed)));
    assert_eq!(status.message.as_deref(), Some("this PC has no default sound output"), "why, in plain words");

    // The PC gets a default output, but that one cannot open either.
    rig.driver.set_default_endpoint(Some("Speakers A"));
    rig.driver.fail_probe("Speakers A");
    std::thread::sleep(Duration::from_millis(2500));
    let status = rig.engine.device();
    assert!(!status.ok);
    assert!(status.message.as_ref().is_some_and(|m| m.contains("Speakers A")), "the retry resolved anew: {status:?}");

    // And when the default is another endpoint that opens, the next retry opens it.
    rig.driver.pass_probe();
    rig.driver.set_default_endpoint(Some("Speakers B"));
    let status = wait_event(&mut rig.events, 6, |e| match e {
        EngineEvent::Device { status, .. } if status.ok => Some(status.clone()),
        _ => None,
    });
    assert_eq!(status.opened.as_deref(), Some("Speakers B"));
    rig.render(8);
    rig.shutdown();
}

#[test]
fn a_named_device_is_untouched_by_the_windows_default() {
    let p = patch(vec![input(1, false)], vec![], 8.0);
    let st = state(p, &[("ana", mix(&[("in:1", 0.0)], 0.0), safety(-6.0, 500))]);
    let mut rig = Rig::new(st, catalog(vec![], vec![]), temp_dir("win-default-named"), 1, 1, no_input());
    rig.render(8);
    assert_eq!(rig.engine.device().opened, None, "a named device runs under its own name");
    let starts = rig.driver.starts();
    // The Windows default output changes, and the named device is gone: the retry asks for the named device only.
    rig.driver.set_default_endpoint(Some("Speakers A"));
    rig.driver.fail_probe("Null");
    rig.driver.lose_device();
    // A named device comes back when it is plugged in again: the alert says what the fault says, never that another
    // device should be chosen.
    let alert = wait_event(&mut rig.events, 5, |e| match e {
        EngineEvent::Alert(a) if a.level == AlertLevel::Danger => Some(a.text.clone()),
        _ => None,
    });
    assert_eq!(alert, "audio device lost: the null device was unplugged");
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(rig.driver.starts(), starts, "nothing else is opened");
    let status = rig.engine.device();
    assert!(!status.ok);
    assert!(status.message.as_ref().is_some_and(|m| m.contains("Null")), "{status:?}");
    rig.driver.pass_probe();
    rig.driver.restore_device();
    let status = wait_event(&mut rig.events, 6, |e| match e {
        EngineEvent::Device { status, .. } if status.ok => Some(status.clone()),
        _ => None,
    });
    assert_eq!(status.opened, None);
    assert_eq!(rig.engine.selected_device(), Some(device()));
    rig.shutdown();
}

#[test]
fn a_selected_windows_default_that_fails_is_resolved_anew_by_its_retries() {
    let mut rig = windows_rig("win-default-select-fails", Some("Speakers A"));
    rig.render(8);
    assert_eq!(rig.engine.device().opened.as_deref(), Some("Speakers A"), "it runs on Speakers A");

    // The endpoint is gone, Windows now has another default output, and that one cannot open either.
    rig.driver.fail_probe("Speakers B");
    rig.driver.set_default_endpoint(Some("Speakers B"));
    rig.driver.lose_device();
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(rig.engine.device().ok, false, "the endpoint it opened is gone");

    // A select of the Windows default device fails: the engine retries the device just chosen.
    let reply = rig.send(EngineCommand::SelectDevice(windows_default())).blocking_recv().expect("engine answers");
    let e = reply.expect_err("Speakers B does not open");
    assert_eq!(e.code, ErrorCode::DeviceError, "{}", e.message);
    assert!(e.message.contains("Speakers B"), "{}", e.message);

    // B's check passes: the retry resolves the default anew and opens B, never the endpoint of the earlier choice.
    rig.driver.pass_probe();
    rig.driver.restore_device();
    let status = wait_event(&mut rig.events, 6, |e| match e {
        EngineEvent::Device { status, .. } if status.ok => Some(status.clone()),
        _ => None,
    });
    assert_eq!(status.opened.as_deref(), Some("Speakers B"), "the endpoint that is the default now");
    assert_eq!(rig.engine.selected_device(), Some(windows_default()));
    rig.render(8);
    rig.shutdown();
}

#[test]
fn a_failed_open_says_why_and_an_open_clears_it() {
    let rig = windows_rig("win-default-message", None);
    let status = rig.engine.device();
    assert_eq!(status.reason, Some(DeviceErrorReason::OpenFailed));
    assert_eq!(status.message.as_deref(), Some("this PC has no default sound output"));
    assert_eq!(status.opened, None);

    rig.driver.set_default_endpoint(Some("Speakers A"));
    rig.ok(EngineCommand::SelectDevice(windows_default()));
    let status = rig.engine.device();
    assert!(status.ok);
    assert_eq!(status.message, None, "an open clears the message");
    assert_eq!(status.reason, None);
    rig.render(8);
    rig.shutdown();
}

// ---- a start waits for its audio (CORE-API 11, 2026-11-30) ----

/// The level at song position `pos` of the songs below: every sample says where it is, and none is silence.
fn ramp_at(pos: usize) -> f32 {
    0.1 + 0.3 * (pos % 48_000) as f32 / 48_000.0
}

/// Such a song of `length` samples at 240 bpm (a bar is 48000), its one stem in the group `drums`.
fn ramp_song(lib: &Path, id: &str, length: u64, sections: &[(&str, SectionKind, u64, u64)]) -> Song {
    let s = song(id, length, 240.0, sections, vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(lib, &s, "drums", |f, _| ramp_at(f));
    s
}

/// The drums on a stereo house output 1, and in ana's phone mix.
fn start_rig(lib: &Path, songs: Vec<Song>, list: Setlist) -> Rig {
    start_rig_with(lib, songs, list, 4096)
}

/// The same, with a ring of `reports` reports.
fn start_rig_with(lib: &Path, songs: Vec<Song>, list: Setlist, reports: usize) -> Rig {
    let outputs = vec![output(1, true, OutputKind::House, "grp:drums")];
    let ana = mix(&[("grp:drums", 0.0)], 0.0);
    let st = state(patch(vec![], outputs, 0.0), &[("ana", ana, safety(-6.0, 500))]);
    Rig::with_reports(st, catalog(songs, vec![list]), lib.to_path_buf(), 0, 2, no_input(), reports)
}

fn pick(index: u32) -> TransportCmd {
    TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(index), item_id: None })
}

fn play_from(section: Option<&str>) -> TransportCmd {
    TransportCmd::Play(TransportPlay { from_section: section.map(str::to_string) })
}

/// The house output over `blocks` blocks.
fn house(rig: &Rig, blocks: usize) -> Vec<f32> {
    channel(&rig.render(blocks), 2, 0)
}

/// Selects and plays the first row while the stem reader loads nothing: 20 silent blocks, and the start waits.
fn held_start(rig: &Rig) {
    rig.engine.hold_stems(true);
    let select = rig.transport(pick(0));
    house(rig, 1);
    accepted(select);
    let play = rig.transport(play_from(None));
    assert_eq!(peak(&house(rig, 20)), 0.0, "the start waits");
    accepted(play);
    rig.engine.flush();
    assert_ne!(rig.engine.transport().state, TransportState::Stopped);
}

/// `out` is the song from `pos` on, no sample missing.
fn plays_from(out: &[f32], pos: usize, what: &str) {
    for (i, x) in out.iter().enumerate() {
        let want = ramp_at(pos + i);
        assert!((x - want).abs() < 1e-4, "{what}: sample {i} is {x} where {want} is expected");
    }
}

/// The desk (its mirror) plays the song at `position`, where the audio is: it pushes the transport 4 times a second.
fn desk_at(rig: &Rig, position: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let at = |info: &TransportInfo| (info.state, info.position);
    while at(&rig.engine.transport()) != (TransportState::Playing, position as u64) {
        assert!(Instant::now() < deadline, "the desk is at {:?}, the audio at {position}", at(&rig.engine.transport()));
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_song_played_before_its_audio_is_loaded_waits_and_plays_from_its_first_sample() {
    for bars in [0, 1u8] {
        let lib = temp_dir("start-late");
        let s = ramp_song(&lib, "s0", 240_000, &[("all", SectionKind::Verse, 0, 240_000)]);
        let rig = start_rig(&lib, vec![s], setlist("set", "s0", bars));
        held_start(&rig);
        let info = rig.engine.transport();
        let state = if bars > 0 { TransportState::CountIn } else { TransportState::Playing };
        assert_eq!((info.state, info.position, info.song_id.as_deref()), (state, 0, Some("s0")));
        assert!(info.waiting);
        rig.engine.hold_stems(false);
        let out = house(&rig, 900);
        let lead = bars as usize * 48_000;
        assert_eq!(peak(&out[..lead]), 0.0, "the count-in is for the ears");
        plays_from(&out[lead..], 0, "a late start");
        assert_eq!(rig.engine.underruns(), 0, "no page was missing");
        desk_at(&rig, out.len() - lead);
        assert!(!rig.engine.transport().waiting);
        rig.shutdown();
    }
}

#[test]
fn a_start_whose_audio_never_comes_begins_after_three_seconds_with_one_warn() {
    let lib = temp_dir("start-never");
    let s = ramp_song(&lib, "s0", 480_000, &[("all", SectionKind::Verse, 0, 480_000)]);
    let mut rig = start_rig(&lib, vec![s], setlist("set", "s0", 0));
    held_start(&rig);
    assert_eq!(peak(&house(&rig, 1_105)), 0.0, "1125 blocks are 3 s");
    rig.engine.flush();
    assert_eq!(rig.engine.transport().position, 0);
    assert_eq!(rig.engine.underruns(), 0, "nothing has begun");
    assert_eq!(alerts_now(&mut rig.events), Vec::<String>::new());
    assert_eq!(peak(&house(&rig, 50)), 0.0, "it plays, and its audio is still not there");
    desk_at(&rig, 50 * BLOCK);
    assert!(rig.engine.underruns() > 0);
    let alerts = alerts_now(&mut rig.events);
    assert!(matches!(&alerts[..], [one] if one.contains("late") && one.contains("s0")), "{alerts:?}");
    // The audio comes where the song is by now.
    rig.engine.hold_stems(false);
    plays_from(&house(&rig, 100), 50 * BLOCK, "the audio came");
    assert_eq!(alerts_now(&mut rig.events), Vec::<String>::new());
    rig.shutdown();
}

#[test]
fn every_stop_and_a_lost_device_end_a_start_that_waits_and_it_never_starts() {
    let stops = [StopWhen::Now, StopWhen::Bar, StopWhen::SectionEnd, StopWhen::Fade];
    for when in stops.into_iter().map(Some).chain([None]) {
        let lib = temp_dir("start-stopped");
        let s = ramp_song(&lib, "s0", 240_000, &[("all", SectionKind::Verse, 0, 240_000)]);
        let mut rig = start_rig(&lib, vec![s], setlist("set", "s0", 1));
        held_start(&rig);
        match when {
            Some(when) => {
                let stop = rig.transport(TransportCmd::Stop(TransportStop { when, fade_ms: None }));
                rig.engine.hold_stems(false);
                assert_eq!(peak(&house(&rig, 100)), 0.0, "{when:?}");
                accepted(stop);
            }
            None => {
                rig.driver.lose_device();
                let device = |ok: bool, rig: &mut Rig| {
                    wait_event(&mut rig.events, 6, |e| match e {
                        EngineEvent::Device { status, .. } if status.ok == ok => Some(()),
                        _ => None,
                    })
                };
                device(false, &mut rig);
                rig.driver.restore_device();
                device(true, &mut rig);
                rig.engine.hold_stems(false);
            }
        }
        assert_eq!(peak(&house(&rig, 1_300)), 0.0, "{when:?}: nothing starts, also after the 3 s");
        rig.engine.flush();
        assert_eq!(rig.engine.transport().state, TransportState::Stopped, "{when:?}");
        // The next play is a start like any other.
        let play = rig.transport(play_from(None));
        let out = house(&rig, 500);
        accepted(play);
        plays_from(&out[48_000..], 0, "the next play");
        rig.shutdown();
    }
}

#[test]
fn ears_faded_while_a_start_waits_stay_silent_when_it_begins() {
    let lib = temp_dir("start-faded");
    let s = ramp_song(&lib, "s0", 240_000, &[("all", SectionKind::Verse, 0, 240_000)]);
    let rig = start_rig(&lib, vec![s], setlist("set", "s0", 0));
    let mut ana = rig.engine.phone_audio("ana");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    held_start(&rig);
    rig.ok(EngineCommand::FadeAllEars);
    rig.engine.hold_stems(false);
    plays_from(&house(&rig, 500), 0, "the house");
    let p = packets(&mut ana, 520);
    assert!(p.iter().skip(400).all(|(_, x)| peak(x) == 0.0), "the ears stay faded");
    rig.shutdown();
}

#[test]
fn a_save_a_reimport_and_a_delete_while_a_start_waits() {
    let late = |from: u64| [("top", SectionKind::Verse, 0, from), ("late", SectionKind::Chorus, from, 240_000)];
    let waiting = |name: &str| {
        let lib = temp_dir(name);
        let s = ramp_song(&lib, "s0", 240_000, &late(120_000));
        let mut list = setlist("set", "s0", 0);
        list.items[0].start_section = Some("late".into());
        let rig = start_rig(&lib, vec![s.clone()], list.clone());
        held_start(&rig);
        (lib, s, list, rig)
    };
    // Saved with its section at another place: the start takes that place.
    let (lib, _, list, rig) = waiting("start-saved");
    let saved = ramp_song(&lib, "s0", 240_000, &late(96_000));
    rig.ok(EngineCommand::SetCatalog(catalog(vec![saved], vec![list])));
    assert_eq!(peak(&house(&rig, 10)), 0.0);
    rig.engine.hold_stems(false);
    plays_from(&house(&rig, 200), 96_000, "a saved section");
    desk_at(&rig, 96_000 + 200 * BLOCK);
    rig.shutdown();

    // Re-imported: the new take from its first sample to its new end.
    let (lib, mut s, list, rig) = waiting("start-reimported");
    reimport_stem(&lib, &s, "drums", 0.3, 4_800);
    s.length_samples += 4_800;
    rig.ok(EngineCommand::SetCatalog(catalog(vec![s], vec![list])));
    rig.engine.hold_stems(false);
    let out = house(&rig, 1_000);
    let take = 120_000 + 4_800;
    assert!(out[..take].iter().all(|x| (*x - 0.3).abs() < 1e-6), "the new take, whole");
    assert_eq!(peak(&out[take..]), 0.0, "and it ends there");
    rig.shutdown();

    // Deleted: nothing starts, also not the loud song that takes its place.
    let lib = temp_dir("start-deleted");
    let s = ramp_song(&lib, "s0", 240_000, &[]);
    let mut rig = start_rig(&lib, vec![s], setlist("set", "s0", 0));
    rig.engine.hold_stems(true);
    let (cue, play) = cue_and_play(&rig, "s0");
    assert_eq!(peak(&house(&rig, 20)), 0.0);
    accepted(cue);
    accepted(play);
    rig.engine.flush();
    assert_eq!(rig.engine.transport().state, TransportState::Playing);
    alerts_now(&mut rig.events);
    let other = song("00", 240_000, 240.0, &[], vec![stem("drums", StemRole::Drums, Some("drums"), true, 2)]);
    write_stem(&lib, &other, "drums", |_, _| 0.9);
    rig.ok(EngineCommand::SetCatalog(catalog(vec![other], vec![])));
    rig.engine.hold_stems(false);
    dropped(&mut rig, "the song was deleted");
    assert_eq!(peak(&house(&rig, 1_300)), 0.0, "nothing starts, also after the 3 s");
    rig.engine.flush();
    assert_eq!(rig.engine.transport().state, TransportState::Stopped);
    rig.shutdown();

    // Its row, or the section it starts at.
    for (why, row) in [("row", true), ("section", false)] {
        let (_, mut s, mut list, mut rig) = waiting("start-dropped");
        alerts_now(&mut rig.events);
        match row {
            true => list.items.clear(),
            false => drop(s.sections.remove(1)),
        }
        rig.ok(EngineCommand::SetCatalog(catalog(vec![s], vec![list])));
        dropped(&mut rig, why);
        rig.shutdown();
    }
}

/// The start that waited was dropped by a save, and the desk hears it as a stop: MIDI's stop, and a warn alert that names
/// the song and says why.
fn dropped(rig: &mut Rig, why: &str) {
    house(rig, 4);
    rig.engine.flush();
    assert_eq!(rig.engine.transport().state, TransportState::Stopped);
    let (mut stops, mut alerts) = (0, Vec::new());
    while let Ok(e) = rig.events.try_recv() {
        match e {
            EngineEvent::Cue { cue, .. } => {
                assert_eq!(cue, Cue::Stop, "{why}");
                stops += 1;
            }
            EngineEvent::Alert(a) => alerts.push(a),
            _ => {}
        }
    }
    assert_eq!(stops, 1, "{why}");
    let warned = |a: &Alert| a.level == AlertLevel::Warn && a.text.contains("\"s0\"") && a.text.contains(why);
    assert!(matches!(&alerts[..], [one] if warned(one)), "{why}: {alerts:?}");
}

#[test]
fn play_from_a_section_waits_until_the_loader_has_its_first_second() {
    let lib = temp_dir("start-section");
    let sections = [("top", SectionKind::Verse, 0, 120_000), ("late", SectionKind::Chorus, 120_000, 240_000)];
    let s = ramp_song(&lib, "s0", 240_000, &sections);
    // The ready item is loaded from its own start, its other sections only by their first 0.25 s.
    let rig = start_rig(&lib, vec![s.clone()], setlist("set", "s0", 0));
    let select = rig.transport(pick(0));
    rig.render(4);
    accepted(select);
    rig.engine.flush();
    rig.engine.hold_stems(true);
    let play = rig.transport(play_from(Some("late")));
    assert_eq!(peak(&house(&rig, 100)), 0.0, "0.25 s is not the audio it starts with");
    accepted(play);
    rig.engine.hold_stems(false);
    plays_from(&house(&rig, 400), 120_000, "a play from a section");
    assert_eq!(rig.engine.underruns(), 0);
    rig.shutdown();

    // From the running click it is loaded before the bar line it waits for, so it starts on that line.
    let rig = start_rig(&lib, vec![s], setlist("set", "s0", 0));
    let select = rig.transport(pick(0));
    let click = rig.transport(TransportCmd::Click(TransportClick { on: true, bpm: Some(240.0), beats: Some(4) }));
    let mut out = house(&rig, 4);
    accepted(select);
    accepted(click);
    let play = rig.transport(play_from(Some("late")));
    out.extend(house(&rig, 700));
    accepted(play);
    assert_eq!(peak(&out[..48_000]), 0.0);
    plays_from(&out[48_000..], 120_000, "a start from the click");
    assert_eq!(rig.engine.underruns(), 0);
    rig.shutdown();
}

#[test]
fn an_auto_next_whose_audio_is_late_waits_at_the_song_end_and_the_desk_with_it() {
    let lib = temp_dir("start-next");
    let a = ramp_song(&lib, "a", 96_050, &[]);
    let (b, c) = (ramp_song(&lib, "b", 240_000, &[]), ramp_song(&lib, "c", 240_000, &[]));
    let mut list = setlist("set", "a", 0);
    list.items[0].transition = Transition::AutoNext;
    for (id, song_id) in [("i2", "b"), ("i3", "c")] {
        list.items.push(SetlistItem { id: id.into(), song_id: song_id.into(), transition: Transition::Stop, ..list.items[0].clone() });
    }
    let rig = start_rig(&lib, vec![a, b, c], list);
    let (select, play) = (rig.transport(pick(0)), rig.transport(play_from(None)));
    let mut out = house(&rig, 400);
    accepted(select);
    accepted(play);
    // All of a is loaded by now; c, chosen here, is not.
    rig.engine.flush();
    rig.engine.hold_stems(true);
    let next = rig.transport(pick(2));
    out.extend(house(&rig, 500));
    accepted(next);
    plays_from(&out[..96_050], 0, "a plays to its end");
    assert_eq!(peak(&out[96_050..]), 0.0, "c waits");
    rig.engine.flush();
    let info = rig.engine.transport();
    assert_eq!((info.state, info.position, info.item_id.as_deref()), (TransportState::Playing, 0, Some("i3")));
    rig.engine.hold_stems(false);
    plays_from(&house(&rig, 100), 0, "c from its first sample");
    desk_at(&rig, 100 * BLOCK);
    assert_eq!(rig.engine.underruns(), 0);
    rig.shutdown();
}

/// `blocks` blocks on the house that the control thread knows nothing of when it takes the commands of `save`: what they
/// make reaches the audio thread after them.
fn raced_save(rig: &Rig, blocks: usize, save: impl FnOnce() -> Vec<EngineCommand>) -> Vec<f32> {
    rig.engine.flush();
    let release = rig.engine.hold_control();
    let saves: Vec<_> = save().into_iter().map(|cmd| rig.send(cmd)).collect();
    let out = channel(&rig.driver.render(blocks, &rig.next_input(blocks)), 2, 0);
    drop(release);
    saves.into_iter().for_each(accepted);
    out
}

/// What a save changes (in the library folder too), and the house level of its song at a position from its next play.
type Save = (&'static str, fn(&Path, &mut Song), fn(usize) -> f32);

/// The saves of the song of `two_drums`: other pages, other levels on the same pages, another bus, another take.
const SAVES: [Save; 4] = [
    ("a stem taken out", |_, s| drop(s.stems.remove(0)), ramp_at),
    ("a level", |_, s| s.stems[0].default_db = -6.0, |f| ramp_at(f) + 0.05 * 10f32.powf(-6.0 / 20.0)),
    ("a group", |_, s| s.stems[0].group = Some("keys".into()), ramp_at),
    (
        "a re-import",
        |lib, s| {
            // As the server does it: the new take is renamed over the old one.
            let draft = temp_dir("start-raced-draft");
            reimport_stem(&draft, s, "drums", 0.3, 4_800);
            let file = Path::new("songs").join(&s.id).join("stems").join("drums.wav");
            std::fs::rename(draft.join(&file), lib.join(&file)).unwrap();
        },
        |_| 0.35,
    ),
];

/// A song like `ramp_song` with a constant 0.05 on top of it, its first stem.
fn two_drums(lib: &Path, id: &str, sections: &[(&str, SectionKind, u64, u64)]) -> Song {
    let stems = ["low", "drums"].map(|id| stem(id, StemRole::Drums, Some("drums"), true, 2));
    let s = song(id, 240_000, 240.0, sections, stems.to_vec());
    write_stem(lib, &s, "low", |_, _| 0.05);
    write_stem(lib, &s, "drums", |f, _| ramp_at(f));
    s
}

fn plays_at(out: &[f32], pos: usize, level: impl Fn(usize) -> f32, what: &str) {
    for (i, x) in out.iter().enumerate() {
        let want = level(pos + i);
        assert!((x - want).abs() < 1e-4, "{what}: sample {i} of {} is {x} where {want} is expected", out.len());
    }
}

#[test]
fn a_save_that_arrives_as_a_start_begins_never_changes_the_audio_of_the_song_that_has_begun() {
    for (i, (what, change, next)) in SAVES.into_iter().enumerate() {
        // A report ring of one: the catalog's own report is lost with the second save.
        for (bars, reports) in [(0, 4096), (1, 4096), (0, 1)].into_iter().take(if i == 0 { 3 } else { 2 }) {
            let what = format!("{what}, {bars} bars, {reports} reports");
            let lib = temp_dir("start-raced");
            let s = two_drums(&lib, "s0", &[("all", SectionKind::Verse, 0, 240_000)]);
            let list = setlist("set", "s0", bars);
            let rig = start_rig_with(&lib, vec![s.clone()], list.clone(), reports);
            held_start(&rig);
            rig.engine.hold_stems(false);
            let mut saved = s;
            let mut out = raced_save(&rig, 4, || {
                change(&lib, &mut saved);
                let copies = if reports == 1 { 2 } else { 1 };
                (0..copies).map(|_| EngineCommand::SetCatalog(catalog(vec![saved.clone()], vec![list.clone()]))).collect()
            });
            let lead = bars as usize * 48_000;
            out.extend(house(&rig, 600 + lead / BLOCK));
            assert_eq!(peak(&out[..lead]), 0.0, "{what}: the count-in is for the ears");
            plays_at(&out[lead..], 0, |f| ramp_at(f) + 0.05, &what);
            assert_eq!(rig.engine.underruns(), 0, "{what}");
            desk_at(&rig, out.len() - lead);
            // The control thread knows what plays: a live mute is heard, and a save goes on leaving it alone.
            set_stem(&rig, "s0", "drums", Some(0.0), true).blocking_recv().unwrap().expect("set_stem accepted");
            house(&rig, 10);
            saved.title = "again".into();
            rig.ok(EngineCommand::SetCatalog(catalog(vec![saved], vec![list])));
            plays_at(&house(&rig, 20), 0, |_| 0.05, &format!("{what}: a live mute"));
            rig.ok(EngineCommand::ClearStemLevels { song_id: "s0".into() });
            house(&rig, 1);
            // What was saved plays from the next start.
            let stop = rig.transport(TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
            house(&rig, 100);
            accepted(stop);
            let play = rig.transport(play_from(None));
            let out = house(&rig, 100 + lead / BLOCK);
            accepted(play);
            plays_at(&out[lead..], 0, next, &format!("{what}: the next play"));
            rig.shutdown();
        }
    }
}

#[test]
fn a_stem_set_by_hand_right_after_a_save_that_arrives_as_a_start_begins_is_heard() {
    // A mute, and the level the save gave the stem: the song that has begun has another one.
    let minus_6 = 0.05 * 10f32.powf(-6.0 / 20.0);
    for (mute, low) in [(true, 0.0), (false, minus_6)] {
        let lib = temp_dir("start-raced-stem");
        let s = two_drums(&lib, "s0", &[]);
        let list = setlist("set", "s0", 0);
        let rig = start_rig(&lib, vec![s.clone()], list.clone());
        held_start(&rig);
        rig.engine.hold_stems(false);
        let mut saved = s;
        saved.stems[0].default_db = -6.0;
        let mut out = raced_save(&rig, 4, || {
            let set = EngineCommand::SetStemLevel { song_id: "s0".into(), stem_id: "low".into(), db: Some(-6.0), mute };
            vec![EngineCommand::SetCatalog(catalog(vec![saved], vec![list])), set]
        });
        out.extend(house(&rig, 60));
        // A stem ramps down in 10 ms.
        plays_at(&out[..512], 0, |f| ramp_at(f) + 0.05, "as it began");
        plays_at(&out[2_048..], 2_048, |f| ramp_at(f) + low, "set by hand");
        assert!(max_step(&out) < 0.02, "no step: {}", max_step(&out));
        rig.shutdown();
    }
}

#[test]
fn a_save_that_moves_the_stem_ids_as_a_start_begins_leaves_a_live_mute_on_the_audio_it_muted() {
    // The same files under each other's ids: the song that has begun plays on with the ids it began with.
    let lib = temp_dir("start-raced-ids");
    let s = two_drums(&lib, "s0", &[]);
    let list = setlist("set", "s0", 0);
    let rig = start_rig(&lib, vec![s.clone()], list.clone());
    held_start(&rig);
    set_stem(&rig, "s0", "drums", Some(0.0), true).blocking_recv().unwrap().expect("set_stem accepted");
    house(&rig, 1);
    rig.engine.hold_stems(false);
    let mut saved = s;
    saved.stems[0].id = "drums".into();
    saved.stems[1].id = "low".into();
    let mut out = raced_save(&rig, 4, || vec![EngineCommand::SetCatalog(catalog(vec![saved], vec![list]))]);
    out.extend(house(&rig, 200));
    plays_at(&out, 0, |_| 0.05, "the drums muted by hand, the low stem not");
    rig.shutdown();
}

#[test]
fn a_save_that_arrives_as_the_next_song_begins_by_itself_never_changes_its_audio() {
    for (what, change, _) in SAVES {
        let lib = temp_dir("start-raced-next");
        let (a, b) = (ramp_song(&lib, "a", 96_050, &[]), two_drums(&lib, "b", &[]));
        let mut list = setlist("set", "a", 0);
        list.items[0].transition = Transition::AutoNext;
        list.items.push(SetlistItem { id: "i2".into(), song_id: "b".into(), transition: Transition::Stop, ..list.items[0].clone() });
        let rig = start_rig(&lib, vec![a.clone(), b.clone()], list.clone());
        let (select, play) = (rig.transport(pick(0)), rig.transport(play_from(None)));
        let mut out = house(&rig, 740);
        accepted(select);
        accepted(play);
        let mut saved = b;
        out.extend(raced_save(&rig, 20, || {
            change(&lib, &mut saved);
            vec![EngineCommand::SetCatalog(catalog(vec![saved, a], vec![list]))]
        }));
        out.extend(house(&rig, 600));
        plays_at(&out[96_050..], 0, |f| ramp_at(f) + 0.05, what);
        assert_eq!(rig.engine.underruns(), 0, "{what}");
        rig.shutdown();
    }
}
