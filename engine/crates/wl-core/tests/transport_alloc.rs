//! `TransportMachine::render` and `TransportMachine::apply` run on the audio thread: they must never allocate or free
//! memory.
mod common;

use common::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use wl_core::cues::{CueWordTable, SLOTS};
use wl_core::transport::TransportMachine;
use wl_core::types::*;

/// Counts allocations and frees made on this thread while counting is on.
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

/// Renders `blocks` blocks from `t`, every start due in them loaded, and returns how many allocations or frees they made.
fn render_counting(m: &mut TransportMachine, t: &mut u64, blocks: u32) -> u64 {
    render_answering(m, t, blocks, true)
}

/// As `render_counting`, with the audio of a start loaded or not.
fn render_answering(m: &mut TransportMachine, t: &mut u64, blocks: u32, loaded: bool) -> u64 {
    COUNT.with(|c| c.set(Some(0)));
    for _ in 0..blocks {
        if m.start_due(*t + 128).is_some() && loaded {
            m.decide_start(*t);
        }
        let plan = m.render(*t, 128);
        std::hint::black_box(&plan);
        *t += 128;
    }
    COUNT.with(|c| c.replace(None)).unwrap()
}

/// Applies `cmd` at `t`: it is accepted and makes no allocation or free.
fn apply_counting(m: &mut TransportMachine, t: u64, cmd: TransportCmd) {
    COUNT.with(|c| c.set(Some(0)));
    let result = m.apply(&cmd, "Ana (leader)", t);
    let n = COUNT.with(|c| c.replace(None)).unwrap();
    assert_eq!(result.map(|events| events.len()), Ok(1), "{cmd:?} is accepted with one event");
    assert_eq!(n, 0, "{cmd:?}: apply allocated or freed");
}

/// Renders up to the next transition due, decides it, and checks neither the decision nor the blocks around it
/// allocated or freed.
fn count_transition(m: &mut TransportMachine, t: &mut u64, go: bool) {
    for _ in 0..20_000 {
        if m.transition_due(*t + 128).is_some() {
            COUNT.with(|c| c.set(Some(0)));
            assert_eq!(m.decide_transition(go, *t), go, "the answer is the one asked for");
            let n = COUNT.with(|c| c.replace(None)).unwrap();
            assert_eq!(n, 0, "the transition decision allocated or freed");
            assert_eq!(render_counting(m, t, 500), 0, "through the transition");
            return;
        }
        assert_eq!(render_counting(m, t, 1), 0, "a block before the transition");
    }
    panic!("no transition came due");
}

/// Renders blocks until a transition runs (a `transport.go_next` starts one at its bar line, through the audio
/// thread's decision), counting allocations.
fn count_until_running(m: &mut TransportMachine, t: &mut u64) {
    for _ in 0..20_000 {
        if m.transition_due(*t + 128).is_some() {
            COUNT.with(|c| c.set(Some(0)));
            assert!(m.decide_transition(true, *t), "the press starts");
            let n = COUNT.with(|c| c.replace(None)).unwrap();
            assert_eq!(n, 0, "the go_next decision allocated or freed");
            return;
        }
        assert_eq!(render_counting(m, t, 1), 0, "a block up to the transition");
        if m.info().transition.is_some() {
            return;
        }
    }
    panic!("no transition started");
}

/// A row with a transition of its own (`transition_ms` and `end_section` only a schema 2 list has).
fn fading_item(song_id: &str, transition: Transition, ms: Option<u32>) -> SetlistItem {
    SetlistItem {
        id: String::new(),
        song_id: song_id.to_string(),
        count_in_bars: 0,
        start_section: None,
        transition,
        transition_ms: ms,
        end_section: None,
        arrangement_id: None,
        notes: String::new(),
    }
}

#[test]
fn render_and_apply_never_allocate_through_count_in_splices_loops_stops_and_auto_next() {
    let short = song("short", 0, &[(0, 120.0, 4, 4)], 192_000, &[("all", SectionKind::Verse, 0, 192_000)]);
    let list = setlist(
        "set",
        vec![
            item("short", 1, None, Transition::AutoNext),
            item("grid", 2, Some("tag"), Transition::AutoNext),
            fading_item("short", Transition::Crossfade, Some(500)),
            fading_item("short", Transition::Overlap, Some(500)),
            fading_item("short", Transition::ClickOn, None),
            fading_item("short", Transition::Stop, None),
        ],
    );
    let mut m = TransportMachine::new(catalog(vec![short, grid_song("grid")], vec![list]), 128);
    let mut t = 0;
    let apply = apply_counting;
    apply(&mut m, t, TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None }));
    apply(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    // Count-in, song, auto_next into item 1 with a two-bar count-in from an off-grid section.
    assert_eq!(render_counting(&mut m, &mut t, 4_000), 0, "count-in and auto_next");
    apply(&mut m, t, TransportCmd::Loop(TransportLoop { section_id: "tag".into(), on: true }));
    assert_eq!(render_counting(&mut m, &mut t, 1_500), 0, "loop splices");
    let jump =
        |section: &str, at| TransportCmd::Jump(TransportJump { section_id: Some(section.into()), block_id: None, at });
    apply(&mut m, t, jump("verse", JumpAt::Beat));
    apply(&mut m, t, TransportCmd::Vamp(TransportVamp { on: true }));
    assert_eq!(render_counting(&mut m, &mut t, 4_000), 0, "jump and vamp");
    // The queue's own commands (CORE-API 11, 2026-11-30): a section-end jump and its cancel, then a repeat.
    apply(&mut m, t, jump("chorus", JumpAt::SectionEnd));
    let id = m.info().queue.first().map(QueueEntry::id).expect("the jump is queued");
    apply(&mut m, t, TransportCmd::Cancel(TransportCancel { queue_id: id }));
    apply(&mut m, t, TransportCmd::Repeat(TransportRepeat { mode: RepeatMode::Once, section_id: None }));
    assert_eq!(render_counting(&mut m, &mut t, 400), 0, "a once repeat");
    apply(&mut m, t, TransportCmd::Repeat(TransportRepeat { mode: RepeatMode::Off, section_id: None }));
    // A fade's own length and its unfade (CORE-API 11, 2026-11-30).
    apply(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::Fade, fade_ms: Some(500) }));
    assert_eq!(render_counting(&mut m, &mut t, 100), 0, "the tracks fade out");
    apply(&mut m, t, TransportCmd::Unfade);
    assert_eq!(render_counting(&mut m, &mut t, 300), 0, "the unfade");
    // A transition's decision, its handover, its stop and its go_next (CORE-API 11, 2026-11-30) run on the audio
    // thread too.
    apply(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    assert_eq!(render_counting(&mut m, &mut t, 100), 0, "the stop ramp");
    apply(&mut m, t, TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(2), item_id: None }));
    apply(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    count_transition(&mut m, &mut t, true);
    apply(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    assert_eq!(render_counting(&mut m, &mut t, 100), 0, "a stop of both songs of a transition");
    apply(&mut m, t, TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None }));
    apply(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    assert_eq!(render_counting(&mut m, &mut t, 1_400), 0, "a count-in and the song's first bar");
    apply(&mut m, t, TransportCmd::GoNext(TransportGoNext { fade_ms: Some(500) }));
    count_until_running(&mut m, &mut t);
    apply(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    assert_eq!(render_counting(&mut m, &mut t, 100), 0, "a stop of a go_next");
    apply(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::Bar, fade_ms: None }));
    assert_eq!(render_counting(&mut m, &mut t, 2_000), 0, "stop ramp");
    assert_eq!(m.info().state, TransportState::Stopped);

    // The click on its own, and a `click_on` item ending into it (CORE-API 11, 2026-11-30 player phase 3): it runs,
    // changes at a beat, a start waits for its bar line and it ends with the stop.
    apply(&mut m, t, TransportCmd::Click(TransportClick { on: true, bpm: Some(90.0), beats: Some(6) }));
    assert_eq!(render_counting(&mut m, &mut t, 300), 0, "the click runs");
    apply(&mut m, t, TransportCmd::Click(TransportClick { on: true, bpm: Some(120.0), beats: Some(4) }));
    assert_eq!(render_counting(&mut m, &mut t, 200), 0, "the click changes tempo");
    apply(&mut m, t, TransportCmd::Click(TransportClick { on: false, bpm: None, beats: None }));
    assert_eq!(render_counting(&mut m, &mut t, 50), 0, "the click stops");
    let row = |i: u32| TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(i), item_id: None });
    apply(&mut m, t, row(4));
    apply(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    assert_eq!(render_counting(&mut m, &mut t, 1_600), 0, "the click_on item and the click after it");
    assert_eq!(m.info().state, TransportState::Click);
    apply(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    assert_eq!(render_counting(&mut m, &mut t, 1_000), 0, "the start waiting for the click's bar line");
    assert_eq!(m.info().state, TransportState::Playing, "the start took the bar line");
    apply(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    assert_eq!(render_counting(&mut m, &mut t, 100), 0, "a stop after the click's start");

    // A start that waits for its audio (CORE-API 11, 2026-11-30): put off, replaced, begun when it is loaded, begun after
    // its 3 s, and ended by a stop.
    apply(&mut m, t, row(1));
    apply(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    assert_eq!(render_answering(&mut m, &mut t, 100, false), 0, "a start waits");
    apply(&mut m, t, row(0));
    apply(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    assert_eq!(render_answering(&mut m, &mut t, 100, false), 0, "another one waits");
    assert_eq!(m.info().state, TransportState::CountIn);
    assert_eq!(render_counting(&mut m, &mut t, 1_000), 0, "it begins");
    assert_eq!(m.info().state, TransportState::Playing);
    apply(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    assert_eq!(render_counting(&mut m, &mut t, 100), 0, "its stop");
    apply(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    assert_eq!(render_answering(&mut m, &mut t, 2_000, false), 0, "a start whose audio never comes");
    assert_eq!(m.info().state, TransportState::Playing);
    apply(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    assert_eq!(render_counting(&mut m, &mut t, 100), 0, "its stop");
    apply(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    assert_eq!(render_answering(&mut m, &mut t, 100, false), 0, "a start to stop");
    apply(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::Fade, fade_ms: None }));
    assert_eq!(render_counting(&mut m, &mut t, 100), 0, "a stop of it");
    assert_eq!(m.info().state, TransportState::Stopped);

    // A new catalog drops the playing song: it plays on from the retired catalog, and once nothing plays from it the
    // next command lets that catalog go without freeing it (the caller takes it).
    apply(&mut m, t, TransportCmd::Cue(TransportCue { song_id: "grid".into(), from_section: None }));
    apply(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    assert_eq!(render_counting(&mut m, &mut t, 10), 0, "playing");
    m.set_catalog(catalog(vec![], vec![]));
    assert!(m.take_released().is_none(), "the playing song's catalog is still in use");
    apply(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    assert_eq!(render_counting(&mut m, &mut t, 100), 0, "the stop ramp of a retired song");
    apply(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    assert!(m.take_released().is_some(), "the retired catalog waits for the caller to drop it");
}

#[test]
fn render_and_apply_never_allocate_while_an_arrangement_plays() {
    // CORE-API 11, 2026-11-30 player phase 5: blocks, their splices and a jump and a seek in arrangement time run on
    // the audio thread too.
    let mut song = song(
        "arr",
        0,
        &[(0, 120.0, 4, 4)],
        384_000,
        &[
            ("a", SectionKind::Verse, 0, 96_000),
            ("b", SectionKind::Chorus, 96_000, 192_000),
            ("c", SectionKind::Bridge, 192_000, 288_000),
        ],
    );
    let block = |id: &str, section: &str, early_beats: u8| ArrangementBlock {
        id: id.into(),
        section_id: section.into(),
        from_bar: None,
        to_bar: None,
        early_beats,
    };
    song.arrangements = vec![Arrangement {
        id: "order".into(),
        name: "order".into(),
        // b follows a without a gap; c is spliced in early (a pickup) and a comes back after it.
        blocks: vec![block("a1", "a", 0), block("b1", "b", 0), block("c1", "c", 1), block("a2", "a", 0)],
    }];
    let mut arranged_row = item("arr", 0, None, Transition::Stop);
    arranged_row.arrangement_id = Some("order".into());
    let list = setlist("set", vec![arranged_row.clone()]);
    let mut m = TransportMachine::new(catalog(vec![song.clone()], vec![list]), 128);
    let mut t = 0;
    let row =
        |index| TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(index), item_id: None });
    apply_counting(&mut m, t, row(0));
    apply_counting(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    // a1 to b1 (no splice), b1 into c1 early (a splice) and c1 to a2.
    assert_eq!(render_counting(&mut m, &mut t, 1_500), 0, "across the blocks' own ends");
    let to_block =
        |id: &str| TransportCmd::Jump(TransportJump { section_id: None, block_id: Some(id.into()), at: JumpAt::Now });
    let jump =
        |section: &str, at| TransportCmd::Jump(TransportJump { section_id: Some(section.into()), block_id: None, at });
    apply_counting(&mut m, t, to_block("b1"));
    assert_eq!(render_counting(&mut m, &mut t, 200), 0, "a jump to a block");
    apply_counting(&mut m, t, jump("c", JumpAt::Bar));
    assert_eq!(render_counting(&mut m, &mut t, 800), 0, "a jump to a section");
    apply_counting(&mut m, t, TransportCmd::Seek(TransportSeek { position: None, arr_position: Some(200_000) }));
    assert_eq!(render_counting(&mut m, &mut t, 200), 0, "a seek in arrangement time");
    apply_counting(&mut m, t, TransportCmd::Repeat(TransportRepeat { mode: RepeatMode::Keep, section_id: None }));
    assert_eq!(render_counting(&mut m, &mut t, 800), 0, "a repeat of the block");
    apply_counting(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::SectionEnd, fade_ms: None }));
    assert_eq!(render_counting(&mut m, &mut t, 400), 0, "a section-end stop");
    apply_counting(&mut m, t, TransportCmd::Stop(TransportStop { when: StopWhen::Now, fade_ms: None }));
    assert_eq!(render_counting(&mut m, &mut t, 200), 0, "the stop ramp");
    // A catalog save while it plays keeps the retired arrangement and allocates nothing in `apply`.
    m.set_catalog(catalog(vec![], vec![]));
    assert_eq!(render_counting(&mut m, &mut t, 10), 0, "nothing to render");

    // The outgoing song of a transition crosses its own blocks' ends too: an overlap from 192000, over the splice into
    // a2 at 288000, to the item's end at 384000.
    let first = SetlistItem { transition: Transition::Overlap, transition_ms: Some(3000), ..arranged_row };
    let list = setlist("set", vec![first, fading_item("arr", Transition::Stop, None)]);
    let mut m = TransportMachine::new(catalog(vec![song], vec![list]), 128);
    let mut t = 0;
    apply_counting(&mut m, t, row(0));
    apply_counting(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    count_transition(&mut m, &mut t, true);
    assert_eq!(render_counting(&mut m, &mut t, 1_500), 0, "the outgoing song's splice and its end");
}

#[test]
fn render_and_apply_never_allocate_while_a_cue_speaks() {
    // CORE-API 11, 2026-11-30 player phase 5: the word table is swapped in off the audio thread, and the cue's bar,
    // its words and its guide's duck run on it.
    let dies = song("cue", 0, &[(0, 120.0, 4, 4)], 1_536_000, &[("a", SectionKind::Verse, 0, 384_000)]);
    let mut later = dies.clone();
    later.id = "later".into();
    later.sections = vec![Section {
        id: "b".into(),
        kind: SectionKind::Chorus,
        label: "b".into(),
        start_sample: 0,
        end_sample: 1_536_000,
    }];
    let cat = catalog(vec![dies, later], vec![setlist("set", vec![item("cue", 0, None, Transition::Stop)])]);
    let mut m = TransportMachine::new(cat.clone(), 128);
    let present = [true; SLOTS];
    let table = Arc::new(CueWordTable::new(&cat, &present));
    COUNT.with(|c| c.set(Some(0)));
    let old = m.set_cue_words(Some(table));
    assert_eq!(COUNT.with(|c| c.replace(None)).unwrap(), 0, "swapping the words in allocates nothing");
    assert!(old.is_none());
    let mut t = 0;
    apply_counting(&mut m, t, TransportCmd::Select(SetlistSelect { setlist_id: "set".into(), index: Some(0), item_id: None }));
    apply_counting(&mut m, t, TransportCmd::Play(TransportPlay::default()));
    assert_eq!(render_counting(&mut m, &mut t, 1_000), 0, "the song's first bars");
    // The verse ends at 384000: its cue bar is 288000 .. 384000, which the jump says the word and the numbers of.
    apply_counting(&mut m, t, TransportCmd::Jump(TransportJump { section_id: Some("a".into()), block_id: None, at: JumpAt::SectionEnd }));
    assert_eq!(render_counting(&mut m, &mut t, 1_500), 0, "the cue's bar, the duck and the words");
    // A cancel inside it: the words fade and the guide comes back, still on the audio thread.
    let id = m.info().queue.first().map(QueueEntry::id).expect("the jump is queued");
    apply_counting(&mut m, t, TransportCmd::Cancel(TransportCancel { queue_id: id }));
    assert_eq!(render_counting(&mut m, &mut t, 100), 0, "the words' and the guide's way back");
    // Turning the words off also swaps a table for the caller to drop, without allocating.
    COUNT.with(|c| c.set(Some(0)));
    let old = m.set_cue_words(None);
    assert_eq!(COUNT.with(|c| c.replace(None)).unwrap(), 0, "swapping the words out allocates nothing");
    assert!(old.is_some(), "the table goes back to the caller");
}
