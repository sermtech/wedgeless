//! The audio callback never allocates or frees memory (CORE-API 1 real-time rules): counted on the thread that runs
//! the NullBackend's callbacks, while songs play with count-in, loops, jumps and stops, packets and meters flow, and
//! mix, routing (monitor outputs patched with their safe start), strip, effect, solo, safety and transport commands apply.
mod common;

use common::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use wl_audio::{EngineCommand, EngineEvent};
use wl_core::routing::ValidPatch;
use wl_core::types::*;

/// `transport.jump` by section (an arrangement block is named instead by `block_id`).
fn jump_to(section: &str, at: JumpAt) -> TransportCmd {
    TransportCmd::Jump(TransportJump { section_id: Some(section.into()), block_id: None, at })
}

struct Counting;

thread_local! {
    static COUNT: Cell<Option<u64>> = const { Cell::new(None) };
}

fn note() {
    let _ = COUNT.try_with(|c| {
        if let Some(n) = c.get() {
            c.set(Some(n + 1));
        }
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note();
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// Allocations and frees on this thread while the driver runs `blocks` callbacks (input built before counting).
fn counted(rig: &Rig, blocks: usize) -> u64 {
    rig.engine.flush();
    let input = rig.next_input(blocks);
    COUNT.with(|c| c.set(Some(0)));
    let out = rig.driver.render(blocks, &input);
    let n = COUNT.with(|c| c.replace(None)).unwrap();
    assert_eq!(out.len(), blocks * BLOCK * rig.outs);
    n
}

/// Renders a stretch in counted pieces of 30 blocks; every piece must cost what one callback's output buffer costs.
fn assert_quiet(rig: &Rig, base: u64, pieces: usize, what: &str) {
    for k in 0..pieces {
        assert_eq!(counted(rig, 30), base, "{what}, piece {k}: the callback allocated or freed");
    }
}

/// The guide bus had a level since the last look: this song has no guide stem, so it is a cue's word.
fn says_a_word(events: &mut tokio::sync::broadcast::Receiver<EngineEvent>) -> bool {
    let mut said = false;
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::Meters(m) = event {
            said |= m.others.get(&Source::Guide).copied().flatten().is_some_and(|db| db > -40.0);
        }
    }
    said
}

#[test]
fn the_audio_callback_never_allocates_or_frees() {
    let lib = temp_dir("alloc");
    let sections = [("a", SectionKind::Verse, 0, 48_000), ("b", SectionKind::Chorus, 48_000, 96_000), ("c", SectionKind::Bridge, 96_000, 240_000)];
    let stems = vec![
        stem("click", StemRole::Click, None, false, 1),
        stem("drums", StemRole::Drums, Some("drums"), true, 2),
        stem("keys", StemRole::Keys, Some("keys"), true, 1),
    ];
    let mut late = song("late", 240_000, 240.0, &sections, stems.clone());
    late.stems.truncate(2);
    for id in ["click", "drums"] {
        write_stem(&lib, &late, id, |f, _| sine(f, 110.0, 0.2));
    }
    let s = song("alloc", 240_000, 240.0, &sections, stems);
    write_stem(&lib, &s, "click", |f, _| if f % 12_000 < 200 { 0.3 } else { 0.0 });
    write_stem(&lib, &s, "drums", |f, ch| sine(f + ch, 110.0, 0.2));
    write_stem(&lib, &s, "keys", |f, _| sine(f, 440.0, 0.1));
    // The pad's WAVs: two keys, so a key change starts a second voice and the old one goes back as trash.
    write_pad(&lib, "warm", "C", 1, 8 * RATE, |f, _| sine(f, 200.0, 0.3));
    write_pad(&lib, "warm", "G", 1, 8 * RATE, |f, _| sine(f, 300.0, 0.3));
    // Two cue packs of long words, so a pack can change while one plays.
    for pack in ["pack", "other"] {
        for word in ["verse", "chorus", "bridge", "1", "2", "3", "4"] {
            write_cue_word(&lib, pack, word, 1.5, |i| sine(i, 1000.0, 0.3));
        }
    }
    let outputs = vec![
        output(1, false, OutputKind::House, "grp:drums"),
        output(2, false, OutputKind::House, "grp:keys"),
        output(3, false, OutputKind::House, "click"),
        output(4, true, OutputKind::Monitor, "mix:ana"),
        output(6, true, OutputKind::Listen, "solo"),
        output(7, false, OutputKind::House, "grp:pads"),
    ];
    let p = confirmed(patch(vec![input(1, false), input(2, true)], outputs, 8.0), &[(3, "click")]);
    let m = mix(
        &[("in:1", 0.0), ("in:2", -6.0), ("grp:drums", -3.0), ("grp:keys", -3.0), ("grp:pads", -3.0), ("click", -6.0), ("fx:reverb", -6.0)],
        -3.0,
    );
    let st = state(p.clone(), &[("ana", m.clone(), safety(-6.0, 500)), ("ben", m.clone(), safety(-9.0, 500))]);
    let input: InputFn = Box::new(|f, ch| sine(f, 200.0 + 100.0 * ch as f64, 0.3));
    let list = setlist("set", "alloc", 1);
    let (saved, saved_list) = (s.clone(), list.clone());
    let rig = Rig::new(st, catalog(vec![s, late.clone()], vec![list]), lib, 3, 9, input);
    let mut ana = rig.engine.phone_audio("ana");
    let mut ben = rig.engine.phone_audio("ben");
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ana".into() });
    rig.ok(EngineCommand::PhoneJoined { musician_id: "ben".into() });
    rig.ok(EngineCommand::SetFxSend { input: 1, fx: FxKind::Reverb, db: Some(-6.0) });
    rig.ok(EngineCommand::Solo(SoloSet { source: "in:1".parse().unwrap(), musician_id: None, on: true }));
    rig.render(1);

    let base = counted(&rig, 1);
    // The driver's output buffer is the one allocation the counter must see; the callbacks add none.
    assert_eq!(base, 1, "one callback costs only the driver's output buffer");
    let first = SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None };
    let _ = rig.transport(TransportCmd::Select(first));
    let _ = rig.transport(TransportCmd::Play(TransportPlay::default()));
    assert_eq!(counted(&rig, 1), base, "transport commands applied in the callback");
    // Count-in (one bar = 1 s) into the song, packets and meters.
    assert_quiet(&rig, base, 15, "count-in and song start");

    // Mix, routing, strip, effect, solo, safety, group and house-delay changes apply at block boundaries.
    rig.ok(EngineCommand::SetMix { musician_id: "ana".into(), mix: mix(&[("in:1", 3.0), ("grp:drums", 0.0)], -1.0) });
    rig.ok(EngineCommand::SetSafety { musician_id: "ben".into(), safety: safety(-12.0, 1000) });
    rig.ok(EngineCommand::SetHouseDelay { ms: 20.0 });
    rig.ok(EngineCommand::SetGroupLevel(GroupLevel { group: "keys".into(), db: Some(-4.0) }));
    // The house mute (CORE-API 11, 2026-11-30): a ramp on the group's house buffer, no allocation.
    rig.ok(EngineCommand::SetGroupMute(GroupMute { group: "keys".into(), on: true }));
    rig.ok(EngineCommand::SetGroupMute(GroupMute { group: "drums".into(), on: true }));
    rig.ok(EngineCommand::Solo(SoloSet { source: "grp:drums".parse().unwrap(), musician_id: Some("ana".into()), on: true }));
    rig.ok(EngineCommand::SetStrip(StripSet { input: 1, module_id: "trim".into(), param: "gain_db".into(), value: ParamValue::Number(3.0) }));
    rig.ok(EngineCommand::SetStripActivity(StripActivity { input: 2, module_id: "comp".into(), on: true }));
    rig.ok(EngineCommand::SetFx(FxSet { fx: FxKind::Reverb, param: "decay_ms".into(), value: ParamValue::Number(2500.0) }));
    rig.ok(EngineCommand::SetFx(FxSet { fx: FxKind::Delay, param: "flavor".into(), value: ParamValue::Text("tape".into()) }));
    rig.ok(EngineCommand::SetPatch(ValidPatch::for_tests(p.clone())));
    // A second output on ana's mix (its own fade-in) and ben's mix onto an output (its monitor path's safe start).
    let mut more = p;
    more.outputs.push(output(8, false, OutputKind::Monitor, "mix:ana"));
    more.outputs.push(output(9, false, OutputKind::Monitor, "mix:ben"));
    rig.ok(EngineCommand::SetPatch(ValidPatch::for_tests(more)));
    rig.ok(EngineCommand::AddMusician { musician_id: "cy".into(), mix: m, safety: safety(-6.0, 500) });
    assert_eq!(counted(&rig, 1), base, "commands applied in the callback");
    assert_quiet(&rig, base, 5, "after the changes");

    // One stem's live level and mute (a ramp on its part, no allocation), a catalog swap under it, and the levels
    // let go again (CORE-API 11, 2026-11-30).
    rig.ok(EngineCommand::SetStemLevel { song_id: "alloc".into(), stem_id: "drums".into(), db: Some(-6.0), mute: false });
    assert_quiet(&rig, base, 10, "a stem level's ramp down");
    rig.ok(EngineCommand::SetCatalog(catalog(vec![saved.clone(), late.clone()], vec![saved_list.clone()])));
    assert_eq!(counted(&rig, 1), base, "a catalog swap applied in the callback");
    assert_quiet(&rig, base, 10, "after the swap");
    rig.ok(EngineCommand::SetStemLevel { song_id: "alloc".into(), stem_id: "drums".into(), db: Some(0.0), mute: true });
    assert_quiet(&rig, base, 10, "a stem mute");
    rig.ok(EngineCommand::ClearStemLevels { song_id: "alloc".into() });
    assert_eq!(counted(&rig, 1), base, "the stored levels let go");
    assert_quiet(&rig, base, 20, "a stem's un-mute ramp up");

    // The pad (CORE-API 11, 2026-11-30): on fades in, a key change crossfades and the old buffer goes back as
    // trash, off fades out. Nothing here allocates or frees.
    rig.ok(set_pad(true, "warm", "C", -6.0, 500));
    assert_eq!(counted(&rig, 1), base, "the pad on applied in the callback");
    assert_quiet(&rig, base, 10, "the pad's on fade");
    rig.ok(set_pad(true, "warm", "G", -6.0, 500));
    assert_eq!(counted(&rig, 1), base, "a pad key change applied in the callback");
    assert_quiet(&rig, base, 10, "the pad's key crossfade");
    rig.ok(set_pad(false, "warm", "G", -6.0, 500));
    assert_quiet(&rig, base, 10, "the pad's off fade");

    rig.ok(EngineCommand::FadeAllEars);
    assert_quiet(&rig, base, 15, "fade all ears");
    rig.ok(EngineCommand::UnfadeAllEars);
    assert_quiet(&rig, base, 5, "unfade");

    let _ = rig.transport(jump_to("b", JumpAt::Now));
    assert_eq!(counted(&rig, 1), base, "a jump applied in the callback");
    assert_quiet(&rig, base, 5, "a jump now");
    let _ = rig.transport(TransportCmd::Loop(TransportLoop { section_id: "b".into(), on: true }));
    assert_eq!(counted(&rig, 1), base, "a loop applied in the callback");
    assert_quiet(&rig, base, 30, "a looping section (splices at its end)");
    let _ = rig.transport(jump_to("c", JumpAt::Beat));
    assert_eq!(counted(&rig, 1), base, "a jump on the beat applied in the callback");
    assert_quiet(&rig, base, 10, "a jump on the beat");
    let _ = rig.transport(TransportCmd::Stop(TransportStop { when: StopWhen::Bar, fade_ms: None }));
    assert_eq!(counted(&rig, 1), base, "a stop applied in the callback");
    assert_quiet(&rig, base, 15, "a stop on the bar and its ramp");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while rig.engine.transport().state != TransportState::Stopped {
        assert!(std::time::Instant::now() < deadline, "the stop happened");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(packets(&mut ana, 10).len() == 10 && packets(&mut ben, 10).len() == 10, "packets flowed");
    // The click on its own runs in the callback too, and changes at a beat (CORE-API 11, 2026-11-30 player phase 3).
    let _ = rig.transport(TransportCmd::Click(TransportClick { on: true, bpm: Some(100.0), beats: Some(4) }));
    assert_eq!(counted(&rig, 1), base, "a click applied in the callback");
    assert_quiet(&rig, base, 40, "the click alone");
    let _ = rig.transport(TransportCmd::Click(TransportClick { on: true, bpm: Some(140.0), beats: None }));
    assert_quiet(&rig, base, 20, "a click tempo change at its next beat");
    let _ = rig.transport(TransportCmd::Click(TransportClick { on: false, bpm: None, beats: None }));
    assert_quiet(&rig, base, 10, "the click's stop");
    // A start that waits for its audio, a save while it does, its audio coming, and its stop (CORE-API 11, 2026-11-30).
    rig.engine.hold_stems(true);
    let _ = rig.transport(TransportCmd::Cue(TransportCue { song_id: "late".into(), from_section: None }));
    let _ = rig.transport(TransportCmd::Play(TransportPlay::default()));
    assert_eq!(counted(&rig, 1), base, "a start applied in the callback");
    assert_quiet(&rig, base, 10, "it waits");
    rig.ok(EngineCommand::SetCatalog(catalog(vec![late.clone(), saved.clone()], vec![saved_list.clone()])));
    assert_eq!(counted(&rig, 1), base, "a save while it waits");
    assert_quiet(&rig, base, 5, "it waits on");
    rig.engine.hold_stems(false);
    rig.engine.flush();
    let release = rig.engine.hold_control();
    let mut renamed = late.clone();
    renamed.title = "renamed".into();
    let save = rig.send(EngineCommand::SetCatalog(catalog(vec![renamed, saved.clone()], vec![saved_list.clone()])));
    rig.driver.render(1, &rig.next_input(1));
    drop(release);
    save.blocking_recv().unwrap().expect("command accepted");
    assert_eq!(counted(&rig, 1), base, "a save that arrives as it begins");
    assert_quiet(&rig, base, 10, "it plays");
    let _ = rig.transport(TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    assert_quiet(&rig, base, 5, "its stop");
    rig.engine.hold_stems(true);
    let _ = rig.transport(TransportCmd::Cue(TransportCue { song_id: "late".into(), from_section: Some("b".into()) }));
    let _ = rig.transport(TransportCmd::Play(TransportPlay::default()));
    assert_quiet(&rig, base, 2, "another start");
    rig.engine.flush();
    assert!(rig.engine.transport().waiting);
    rig.ok(EngineCommand::SetCatalog(catalog(vec![saved], vec![saved_list])));
    assert_eq!(counted(&rig, 1), base, "a save that drops it");
    rig.engine.flush();
    assert_eq!(rig.engine.transport().state, TransportState::Stopped);
    rig.engine.hold_stems(false);
    // A spoken cue in the last bar of "c" (192000..240000): its words start in the callback, another pack and then none
    // fade them out mid-word, and the packs they held go back as trash.
    rig.ok(set_cues(true, Some("pack"), -6.0));
    let _ = rig.transport(TransportCmd::Cue(TransportCue { song_id: "alloc".into(), from_section: Some("c".into()) }));
    let _ = rig.transport(TransportCmd::Play(TransportPlay::default()));
    assert_eq!(counted(&rig, 1), base, "the cued song started in the callback");
    let _ = rig.transport(jump_to("a", JumpAt::SectionEnd));
    assert_eq!(counted(&rig, 1), base, "the cues and a jump at the section's end applied in the callback");
    let mut events = rig.engine.events();
    let mut piece = 0;
    while !says_a_word(&mut events) {
        piece += 1;
        assert!(piece < 60, "no cue was said");
        assert_quiet(&rig, base, 1, "to the cue bar");
    }
    rig.ok(set_cues(true, Some("other"), -6.0));
    assert_eq!(counted(&rig, 1), base, "another pack applied mid-word in the callback");
    assert_quiet(&rig, base, 3, "the old pack's words fade out and it goes back");
    rig.ok(set_cues(false, None, -6.0));
    assert_eq!(counted(&rig, 1), base, "the cues off applied in the callback");
    assert_quiet(&rig, base, 3, "the cues are off");
    rig.shutdown();
}
