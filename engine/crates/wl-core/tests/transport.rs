//! CORE-API 5.2 and SONG-PACKAGE 4: the transport state machine and its per-block render plans.
mod common;

use common::*;
use std::collections::VecDeque;
use std::sync::Arc;
use wl_core::cues::{CueWordTable, SLOTS, WORDS};
use wl_core::transport::*;
use wl_core::types::*;

const BLOCK: u32 = 128;
const BY: &str = "Ana (leader)";

/// A machine driven block by block, keeping every plan with its block start.
struct Rig {
    m: TransportMachine,
    t: u64,
    plans: Vec<(u64, RenderPlan)>,
    /// The next item's first second is not loaded: every transition due is held (CORE-API 11, 2026-11-30).
    hold: bool,
    /// No start finds its audio loaded: it waits (CORE-API 11, 2026-11-30).
    unloaded: bool,
    /// The catalog the machine plays, so a pack's word table can be built for it.
    catalog: Arc<Catalog>,
}

impl Rig {
    fn new(catalog: Arc<Catalog>) -> Self {
        Rig { m: TransportMachine::new(catalog.clone(), BLOCK), t: 0, plans: Vec::new(), hold: false, unloaded: false, catalog }
    }

    /// Swaps a pack's words in as the control thread does: `present` says which words it has (CORE-API 11,
    /// 2026-11-30 player phase 5).
    fn cues_on(&mut self, present: [bool; SLOTS]) {
        let table = CueWordTable::new(&self.catalog, &present);
        self.m.set_cue_words(Some(Arc::new(table)));
    }

    /// Asks the machine for the transition and the start due in the next block, as the audio thread does, and answers
    /// them: `Some` with the transition's answer when one was taken.
    fn decide(&mut self) -> Option<bool> {
        let answer = self.m.transition_due(self.t + BLOCK as u64).map(|_| {
            let go = !self.hold;
            self.m.decide_transition(go, self.t);
            go
        });
        if !self.unloaded && self.m.start_due(self.t + BLOCK as u64).is_some() {
            self.m.decide_start(self.t);
        }
        answer
    }

    /// Renders one block (no decision: the caller made it).
    fn block(&mut self) {
        let plan = self.m.render(self.t, BLOCK);
        check_plan(&plan, BLOCK);
        self.plans.push((self.t, plan));
        self.t += BLOCK as u64;
    }

    fn cmd(&mut self, cmd: TransportCmd) -> Result<Vec<TransportEvent>, ErrorCode> {
        self.m.apply(&cmd, BY, self.t).map(|events| events.to_vec())
    }

    /// Applies a command in someone else's name (two people at two phones).
    fn cmd_by(&mut self, cmd: TransportCmd, by: &str) -> Result<Vec<TransportEvent>, ErrorCode> {
        self.m.apply(&cmd, by, self.t).map(|events| events.to_vec())
    }

    /// Renders whole blocks until engine time `until` (rounded up to a block), deciding each transition due first.
    fn run_to(&mut self, until: u64) {
        while self.t < until {
            self.decide();
            self.block();
        }
    }

    fn run(&mut self, frames: u64) {
        let until = self.t + frames;
        self.run_to(until);
    }

    /// Every run as (engine time of its first frame, run).
    fn runs(&self) -> Vec<(u64, StemRun)> {
        self.plans.iter().flat_map(|(t, p)| p.runs.iter().map(move |r| (t + r.frame as u64, *r))).collect()
    }

    /// What plays at engine time `t`: (song, song position, gain) of every run covering it.
    fn audio_at(&self, t: u64) -> Vec<(SongKey, u64, f32)> {
        let (start, plan) = self.plans.iter().find(|(s, _)| *s <= t && t < s + BLOCK as u64).expect("rendered");
        let frame = (t - start) as u32;
        plan.runs
            .iter()
            .filter(|r| r.frame <= frame && frame < r.frame + r.len)
            .map(|r| (r.song, r.position + (frame - r.frame) as u64, r.gain_at(frame - r.frame, r.len)))
            .collect()
    }

    /// The click and guide gain of one song at engine time `t`.
    fn click_of(&self, t: u64, song: SongKey) -> f32 {
        let (start, plan) = self.plans.iter().find(|(s, _)| *s <= t && t < s + BLOCK as u64).expect("rendered");
        let frame = (t - start) as u32;
        plan.runs
            .iter()
            .filter(|r| r.song == song && r.frame <= frame && frame < r.frame + r.len)
            .map(|r| r.click_gain_at(frame - r.frame, r.len))
            .sum()
    }

    /// The gain one song plays at engine time `t` (its runs summed).
    fn gain_of(&self, t: u64, song: SongKey) -> f32 {
        self.audio_at(t).iter().filter(|a| a.0 == song).map(|a| a.2).sum()
    }

    fn markers(&self) -> Vec<(u64, TransportEvent)> {
        self.plans.iter().flat_map(|(t, p)| p.markers.iter().map(move |m| (t + m.frame as u64, m.event))).collect()
    }

    fn marker_times(&self, event: TransportEvent) -> Vec<u64> {
        self.markers().into_iter().filter(|(_, e)| *e == event).map(|(t, _)| t).collect()
    }

    fn clicks(&self) -> Vec<(u64, bool)> {
        self.plans.iter().flat_map(|(t, p)| p.clicks.iter().map(move |c| (t + c.frame as u64, c.accent))).collect()
    }

    fn info(&self) -> TransportInfo {
        self.m.info()
    }

    /// Every spoken cue of the rendered plans: (engine time, the word's name).
    fn cues(&self) -> Vec<(u64, &'static str)> {
        self.plans
            .iter()
            .flat_map(|(t, p)| p.cues.iter().map(move |c| (t + c.frame as u64, WORDS[c.word as usize])))
            .collect()
    }

    /// Where the plan stops the cue words: (engine time, frames).
    fn cue_stops(&self) -> Vec<(u64, u32)> {
        self.plans.iter().filter_map(|(t, p)| p.cue_stop.map(|s| (t + s.frame as u64, s.len))).collect()
    }

    /// The guide's own gain at engine time `t`: 1 where no ramp of its block covers the frame.
    fn guide_at(&self, t: u64) -> f32 {
        let (start, plan) = self.plans.iter().find(|(s, _)| *s <= t && t < s + BLOCK as u64).expect("rendered");
        let frame = (t - start) as u32;
        for r in &plan.guide {
            if r.frame <= frame && frame < r.frame + r.len {
                let q = r.from + (r.to - r.from) * ((frame - r.frame) as f32 / r.len as f32);
                return if r.power { (q * std::f32::consts::FRAC_PI_2).sin() } else { q };
            }
        }
        1.0
    }
}

/// Every plan stays inside its block.
fn check_plan(plan: &RenderPlan, frames: u32) {
    for r in &plan.runs {
        assert!(r.len > 0 && r.frame + r.len <= frames, "run outside the block: {r:?}");
    }
    assert_eq!(plan.dropped, 0, "the plan ran out of runs");
    assert!(plan.clicks.iter().all(|c| c.frame < frames));
    assert!(plan.markers.iter().all(|m| m.frame < frames));
    assert!(plan.cues.iter().all(|c| c.frame < frames), "a cue outside the block: {plan:?}");
    assert!(plan.guide.iter().all(|g| g.frame + g.len <= frames), "a guide ramp outside the block: {plan:?}");
    assert!(plan.cue_stop.is_none_or(|s| s.frame < frames));
}

fn play() -> TransportCmd {
    TransportCmd::Play(TransportPlay { from_section: None })
}

fn cue(song: &str, section: Option<&str>) -> TransportCmd {
    TransportCmd::Cue(TransportCue { song_id: song.into(), from_section: section.map(str::to_string) })
}

fn stop(when: StopWhen) -> TransportCmd {
    TransportCmd::Stop(TransportStop { when, fade_ms: None })
}

/// `transport.stop {when: "fade"}` with a length of its own, or with none (the show setting).
fn fade(ms: Option<u32>) -> TransportCmd {
    TransportCmd::Stop(TransportStop { when: StopWhen::Fade, fade_ms: ms })
}

fn jump(section: &str, at: JumpAt) -> TransportCmd {
    TransportCmd::Jump(TransportJump { section_id: Some(section.into()), block_id: None, at })
}

fn looping(section: &str, on: bool) -> TransportCmd {
    TransportCmd::Loop(TransportLoop { section_id: section.into(), on })
}

fn select(setlist: &str, index: u32) -> TransportCmd {
    TransportCmd::Select(SetlistSelect { setlist_id: setlist.into(), index: Some(index), item_id: None })
}

/// `setlist.select {item_id}`: the same item, named by the id that never changes.
fn select_item(setlist: &str, item_id: &str) -> TransportCmd {
    TransportCmd::Select(SetlistSelect { setlist_id: setlist.into(), index: None, item_id: Some(item_id.into()) })
}

/// The fixture setlist over the fixture song and a copy of it named after item 1.
/// A row with everything a schema 2 item can carry (`transition_ms` for a crossfade or an overlap, `end_section`).
fn item_full(song_id: &str, transition: Transition, ms: Option<u32>, end: Option<&str>) -> SetlistItem {
    SetlistItem {
        id: String::new(),
        song_id: song_id.to_string(),
        count_in_bars: 0,
        start_section: None,
        transition,
        transition_ms: ms,
        end_section: end.map(str::to_string),
        arrangement_id: None,
        notes: String::new(),
    }
}

/// Plays the list's first row from its start (no count-in).
fn playing(rig: &mut Rig) {
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
}

/// Every plan held every run it asked for: the capacities cover a transition, a splice and a stop.
fn no_dropped_runs(rig: &Rig) {
    let dropped: u32 = rig.plans.iter().map(|(_, p)| p.dropped).sum();
    assert_eq!(dropped, 0, "a block plan ran out of runs");
}

fn fixture_catalog() -> Arc<Catalog> {
    let ggf: Song = doc("song-valid.json");
    let mut pysp = ggf.clone();
    pysp.id = "paper-boats".into();
    catalog(vec![ggf, pysp], vec![doc("setlist-valid.json")])
}

fn grid_catalog() -> Arc<Catalog> {
    catalog(vec![grid_song("grid"), grid_song("other")], vec![])
}

/// A 4 s song (one section, 120 bpm 4/4 from sample 0).
fn short_song(song_id: &str) -> Song {
    song(song_id, 0, &[(0, 120.0, 4, 4)], 192_000, &[("all", SectionKind::Verse, 0, 192_000)])
}

/// The songs a, b and c, with that setlist's rows in `order`: every row keeps the id it came with.
fn reordered(list: &Setlist, order: &[usize]) -> Arc<Catalog> {
    let items = order.iter().map(|&i| list.items[i].clone()).collect();
    catalog(vec![short_song("a"), short_song("b"), short_song("c")], vec![Setlist { items, ..list.clone() }])
}

/// The three songs and the setlist as saved, nothing reordered yet.
fn three_rows(list: &Setlist) -> Arc<Catalog> {
    reordered(list, &(0..list.items.len()).collect::<Vec<_>>())
}

/// How many songs have started (a `SongStart` marker carries the row it was started from).
fn song_starts(rig: &Rig) -> usize {
    rig.markers().into_iter().filter(|(_, e)| matches!(e, TransportEvent::SongStart { .. })).count()
}

/// Starts the grid song from `section` (a cued song: no count-in) at engine time `at` (a block boundary).
fn grid_playing_from(section: &str, at: u64) -> Rig {
    let mut rig = Rig::new(grid_catalog());
    rig.run_to(at);
    rig.cmd(cue("grid", Some(section))).unwrap();
    rig.cmd(play()).unwrap();
    rig
}

fn gain_sum_sq(audio: &[(SongKey, u64, f32)]) -> f32 {
    audio.iter().map(|a| a.2 * a.2).sum()
}

/// The song's gain at engine time `t`: every run covering it, summed (a splice's two sides).
fn gain_at(rig: &Rig, t: u64) -> f32 {
    rig.audio_at(t).iter().map(|a| a.2).sum()
}

/// The largest step in that gain from one sample to the next, over `len` samples from `t0`.
fn largest_step(rig: &Rig, t0: u64, len: u64) -> f32 {
    let mut prev = gain_at(rig, t0);
    let mut worst = 0.0f32;
    for t in t0 + 1..=t0 + len {
        let g = gain_at(rig, t);
        worst = worst.max((g - prev).abs());
        prev = g;
    }
    worst
}

#[test]
fn play_starts_the_setlist_item_with_its_count_in_and_the_pickup_under_it() {
    let mut rig = Rig::new(fixture_catalog());
    rig.cmd(select("2026-11-29", 0)).unwrap();
    rig.run_to(1280);
    let t0 = rig.t;
    assert_eq!(rig.cmd(play()), Ok(vec![TransportEvent::Changed]));
    rig.run(20 * 128);
    assert_eq!(rig.info().state, TransportState::CountIn);
    rig.run(200_000);
    // Item 0: 1 bar at 72 bpm (beat 40000) from position 0; bar 1 is at 48000, so the 48000-sample pickup starts
    // 112000 after play and the count-in clicks end a beat before bar 1.
    assert_eq!(
        rig.clicks(),
        vec![(t0, true), (t0 + 40_000, false), (t0 + 80_000, false), (t0 + 120_000, false)]
    );
    let first = rig.runs()[0];
    assert_eq!((first.0, first.1.position, first.1.fade), (t0 + 112_000, 0, Fade::Unity));
    assert_eq!(rig.audio_at(t0 + 112_000 - 1), vec![], "silent before the pickup");
    assert_eq!(rig.marker_times(TransportEvent::SongStart { song: SongKey(0), setlist_index: Some(0) }), vec![t0 + 112_000]);
    assert_eq!(rig.marker_times(TransportEvent::SectionStart { song: SongKey(0), index: 0 }), vec![t0 + 160_000]);
    assert_eq!(rig.audio_at(t0 + 160_000), vec![(SongKey(0), 48_000, 1.0)], "bar 1 lands on the count-in's end");
    let info = rig.info();
    assert_eq!(info.state, TransportState::Playing);
    assert_eq!(
        (info.song_id.as_deref(), info.setlist_id.as_deref(), info.index, info.section_id.as_deref()),
        (Some("gentle-hill"), Some("2026-11-29"), Some(0), Some("intro"))
    );
    assert_eq!(info.by.as_deref(), Some(BY));
}

#[test]
fn a_pickup_longer_than_the_count_in_plays_at_once_and_the_clicks_come_later() {
    let s = song("long-pickup", 200_000, &[(200_000, 72.0, 4, 4)], 4_000_000, &[]);
    let list = setlist("set", vec![item("long-pickup", 1, None, Transition::Stop)]);
    let mut rig = Rig::new(catalog(vec![s], vec![list]));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(210_000);
    assert_eq!(rig.runs()[0].0, 0, "the pickup is never cut");
    let at: Vec<u64> = rig.clicks().iter().map(|c| c.0).collect();
    assert_eq!(at, vec![40_000, 80_000, 120_000, 160_000]);
    assert_eq!(rig.audio_at(200_000), vec![(SongKey(0), 200_000, 1.0)]);
}

#[test]
fn stop_now_ramps_out_over_50_ms_from_that_moment_then_reports_stopped() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    let t = rig.t;
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.run(4_000);
    let pos = 384_000 + t;
    let at = |dt: u64| rig.audio_at(t + dt);
    assert_eq!(at(0), vec![(SongKey(0), pos, 1.0)]);
    let half = at(1200);
    assert_eq!((half.len(), half[0].1), (1, pos + 1200));
    assert!((half[0].2 - 0.5).abs() < 1e-3, "linear ramp: {half:?}");
    assert!(at(2399)[0].2 < 0.001);
    assert_eq!(at(2400), vec![], "silent after 50 ms");
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![t + 2400]);
    assert_eq!(rig.info().state, TransportState::Stopped);
}

#[test]
fn a_fade_out_lowers_the_song_over_three_seconds_to_silence_then_stops() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    let t = rig.t;
    assert_eq!(rig.cmd(stop(StopWhen::Fade)), Ok(vec![TransportEvent::Changed]));
    let info = rig.info();
    assert_eq!(info.state, TransportState::Playing, "the mode keeps while the tracks fade");
    assert!(
        matches!(info.pending, Some(Pending::FadeOut { by: Some(ref by), ms_left }) if by == BY && ms_left == 3000),
        "{:?}",
        info.pending
    );
    rig.run(144_000 + 400);
    // A raised cosine: gain = (1 + cos(pi p)) / 2 over the 3 s (144000 samples).
    let gain = |dt: u64| rig.audio_at(t + dt)[0].2;
    assert!((gain(0) - 1.0).abs() < 1e-3, "{}", gain(0));
    for (dt, want) in [(36_000, 0.8536), (72_000, 0.5), (108_000, 0.1464)] {
        assert!((gain(dt) - want).abs() < 1e-2, "{dt}: {} vs {want}", gain(dt));
    }
    assert_eq!(rig.audio_at(t + 143_999).len(), 1, "still a run in the last 3 s sample");
    assert_eq!(rig.audio_at(t + 144_000), vec![], "silent from 3 s on");
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![t + 144_000]);
    let info = rig.info();
    assert_eq!((info.state, info.pending), (TransportState::Stopped, None));
}

#[test]
fn every_transport_command_but_stop_now_and_unfade_is_busy_while_the_tracks_fade() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    rig.cmd(stop(StopWhen::Fade)).unwrap();
    rig.run(12_800);
    assert_eq!(rig.cmd(play()), Err(ErrorCode::Busy));
    assert_eq!(rig.cmd(cue("grid", None)), Err(ErrorCode::Busy));
    assert_eq!(rig.cmd(jump("tag", JumpAt::Now)), Err(ErrorCode::Busy));
    assert_eq!(rig.cmd(looping("verse", true)), Err(ErrorCode::Busy));
    assert_eq!(rig.cmd(TransportCmd::Vamp(TransportVamp { on: true })), Err(ErrorCode::Busy));
    let seek = TransportCmd::Seek(TransportSeek { position: Some(0), arr_position: None });
    assert_eq!(rig.cmd(seek), Err(ErrorCode::Busy));
    assert_eq!(rig.cmd(select("2026-11-29", 0)), Err(ErrorCode::Busy));
    assert_eq!(rig.cmd(TransportCmd::Next), Err(ErrorCode::Busy));
    assert_eq!(rig.cmd(TransportCmd::Prev), Err(ErrorCode::Busy));
    assert_eq!(rig.cmd(stop(StopWhen::Bar)), Err(ErrorCode::Busy));
    assert_eq!(rig.cmd(stop(StopWhen::Fade)), Err(ErrorCode::Busy), "no second fade");
    // `transport.unfade` is the one command that acts while the tracks fade (CORE-API 11, 2026-11-30).
    assert_eq!(rig.cmd(TransportCmd::Unfade), Ok(vec![TransportEvent::Changed]));
    rig.run(24_000 + 400);
    assert_eq!(rig.info().state, TransportState::Playing, "the unfade lets the song play on");
    assert_eq!(rig.info().pending, None);
    // a fade can start again, and once it is over every command works
    rig.cmd(stop(StopWhen::Fade)).unwrap();
    rig.run(144_000 + 256);
    assert_eq!(rig.info().state, TransportState::Stopped);
    assert!(rig.cmd(play()).is_ok(), "commands work again once the fade is over");
}

#[test]
fn a_fade_of_its_own_length_stops_exactly_at_its_end() {
    for ms in [500u32, 15_000] {
        let mut rig = grid_playing_from("verse", 0);
        rig.run(10_240);
        let t = rig.t;
        rig.cmd(fade(Some(ms))).unwrap();
        let len = ms as u64 * 48;
        rig.run(len + 256);
        // a raised cosine over its own length: half gain half way, silence from its end on
        assert!((gain_at(&rig, t + len / 2) - 0.5).abs() < 1e-2, "{ms} ms: half way");
        assert_eq!(rig.audio_at(t + len - 1).len(), 1, "{ms} ms: the last sample of the fade");
        assert_eq!(rig.audio_at(t + len), vec![], "{ms} ms: silent from its own end on");
        assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![t + len], "{ms} ms");
    }
}

#[test]
fn a_fade_length_outside_500_to_15000_is_out_of_range() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    for ms in [0u32, 499, 15_001, 300_000] {
        assert_eq!(rig.cmd(fade(Some(ms))), Err(ErrorCode::OutOfRange), "{ms} ms");
    }
    assert_eq!(rig.info().pending, None, "a refused fade starts nothing");
    assert_eq!(rig.info().state, TransportState::Playing);
    assert!(rig.cmd(fade(Some(15_000))).is_ok());
    assert!(matches!(rig.info().pending, Some(Pending::FadeOut { .. })));
}

#[test]
fn a_fade_length_with_another_kind_of_stop_is_bad_message() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    for when in [StopWhen::Now, StopWhen::Bar, StopWhen::SectionEnd] {
        let cmd = TransportCmd::Stop(TransportStop { when, fade_ms: Some(600) });
        assert_eq!(rig.cmd(cmd), Err(ErrorCode::BadMessage), "{when:?}");
    }
    assert_eq!(rig.info().state, TransportState::Playing, "a refused stop leaves the song playing");
    assert_eq!(rig.info().pending, None);
}

#[test]
fn unfade_climbs_back_from_the_gain_reached_to_full_in_500_ms_without_a_step() {
    for fraction in [0.1f64, 0.5, 0.999] {
        let mut rig = grid_playing_from("verse", 0);
        rig.run(10_240);
        rig.cmd(fade(Some(6_000))).unwrap();
        rig.run((6_000.0 * 48.0 * fraction) as u64 + 128);
        let t = rig.t;
        let g0 = gain_at(&rig, t - 1);
        rig.cmd(TransportCmd::Unfade).unwrap();
        rig.run(25_512);
        // from the gain the fade reached, along a raised cosine to full, with no step on the way
        assert!((gain_at(&rig, t) - g0).abs() < 1e-3, "{fraction}: starts at the gain reached: {} vs {g0}", gain_at(&rig, t));
        let step = largest_step(&rig, t - 8, 24_000 + 8);
        assert!(step < 1e-3, "{fraction}: the largest step is {step}");
        assert!((gain_at(&rig, t + 12_000) - (g0 + 1.0) * 0.5).abs() < 1e-3, "{fraction}: half way home");
                // full at the end of the 500 ms (the song's gain is interpolated across a block: 2.7 ms of 500)
        assert!(gain_at(&rig, t + 24_000) > 1.0 - 1e-4, "{fraction}: full after 500 ms: {}", gain_at(&rig, t + 24_000));
        assert!((gain_at(&rig, t + 24_128) - 1.0).abs() < 1e-6, "{fraction}: full after 500 ms");
        assert!((gain_at(&rig, t + 25_000) - 1.0).abs() < 1e-6, "{fraction}: the song plays on at full");
        assert_eq!(rig.info().pending, None, "{fraction}: nothing is queued");
        assert_eq!(rig.info().state, TransportState::Playing, "{fraction}");
    }
}

#[test]
fn unfade_when_no_fade_runs_is_not_playing() {
    // playing, but not fading
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    assert_eq!(rig.cmd(TransportCmd::Unfade), Err(ErrorCode::NotPlaying));
    // stopped
    let mut rig = Rig::new(grid_catalog());
    rig.run(1_280);
    assert_eq!(rig.cmd(TransportCmd::Unfade), Err(ErrorCode::NotPlaying));
    // the fade is over: the transport stopped with it
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    rig.cmd(fade(Some(500))).unwrap();
    rig.run(24_000 + 2_400 + 256);
    assert_eq!(rig.info().state, TransportState::Stopped);
    assert_eq!(rig.cmd(TransportCmd::Unfade), Err(ErrorCode::NotPlaying));
}

#[test]
fn a_new_fade_during_an_unfade_starts_from_the_gain_reached() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    rig.cmd(fade(Some(2_000))).unwrap();
    rig.run(48_000); // 1 s of the 2 s: half gain
    rig.cmd(TransportCmd::Unfade).unwrap();
    rig.run(12_000); // 250 ms of the 500 ms unfade: three quarters of the way back
    let t = rig.t;
    let g0 = gain_at(&rig, t - 1);
    assert!((g0 - 0.75).abs() < 1e-2, "three quarters of the way back: {g0}");
    rig.cmd(fade(Some(1_000))).unwrap();
    rig.run(48_000 + 256);
    assert!((gain_at(&rig, t) - g0).abs() < 1e-3, "no step into the new fade: {} vs {g0}", gain_at(&rig, t));
    let step = largest_step(&rig, t - 8, 48_000);
    assert!(step < 1e-3, "the largest step is {step}");
    assert_eq!(rig.audio_at(t + 48_000), vec![], "silent from the new fade's own end on");
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![t + 48_000]);
}

#[test]
fn stop_now_during_an_unfade_ramps_from_the_gain_reached() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    rig.cmd(fade(Some(2_000))).unwrap();
    rig.run(48_000);
    rig.cmd(TransportCmd::Unfade).unwrap();
    rig.run(12_000);
    let t = rig.t;
    let g0 = gain_at(&rig, t - 1);
    rig.cmd(stop(StopWhen::Now)).unwrap();
    let ramp = (g0 as f64 * 2_400.0).ceil() as u64;
    rig.run(ramp + 256);
    assert!((gain_at(&rig, t) - g0).abs() < 1e-3, "no step: {} vs {g0}", gain_at(&rig, t));
    let step = largest_step(&rig, t - 8, ramp);
    assert!(step < 1e-3, "the largest step is {step}");
    assert_eq!(rig.audio_at(t + ramp), vec![], "silent after the 50 ms ramp");
    let stopped = rig.marker_times(TransportEvent::Stopped);
    assert_eq!(stopped.len(), 1);
    assert!(stopped[0].abs_diff(t + ramp) <= 1, "stopped {stopped:?}");
}

#[test]
fn a_jump_during_an_unfade_keeps_the_gain_continuous() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    rig.cmd(fade(Some(2_000))).unwrap();
    rig.run(48_000);
    rig.cmd(TransportCmd::Unfade).unwrap();
    rig.run(12_000);
    let t = rig.t;
    rig.cmd(jump("chorus", JumpAt::Now)).unwrap();
    rig.run(12_000 + 512);
    let before = gain_at(&rig, t - 1);
    assert_eq!(rig.audio_at(t).len(), 2, "old and new side at the splice");
    assert!((gain_at(&rig, t) - before).abs() < 1e-3, "no step at the splice: {before} -> {}", gain_at(&rig, t));
    // after the crossfade only the new side plays, and the unfade carries the gain on from there without a step
    let step = largest_step(&rig, t + 240, 1_000);
    assert!(step < 1e-3, "the largest step after the splice is {step}");
    assert!((gain_at(&rig, t + 12_000) - 1.0).abs() < 1e-4, "the unfade goes on to full after the splice");
    assert!((gain_at(&rig, t + 12_128) - 1.0).abs() < 1e-6, "full at its end");
}

#[test]
fn the_fade_out_entry_counts_the_ms_left_down() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    let left = |rig: &Rig| match rig.info().pending {
        Some(Pending::FadeOut { ms_left, .. }) => ms_left,
        other => panic!("no fade out: {other:?}"),
    };
    rig.cmd(fade(Some(6_000))).unwrap();
    assert_eq!(left(&rig), 6_000);
    rig.run(48_000);
    let after_one = left(&rig);
    assert!(after_one.abs_diff(5_000) < 5, "a second in: {after_one}");
    rig.run(48_000);
    let after_two = left(&rig);
    assert!(after_two.abs_diff(4_000) < 5, "two seconds in: {after_two}");
    assert!(after_two < after_one, "it falls");
}

#[test]
fn the_queue_shows_the_fade_out_with_ms_left_an_unfade_empties_it_and_a_second_fade_gets_a_new_id() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    let shown = |rig: &Rig| match rig.info().queue.as_slice() {
        [QueueEntry::FadeOut { id, by, ms_left, .. }] => Some((*id, by.clone(), *ms_left)),
        _ => None,
    };
    rig.cmd(fade(Some(6_000))).unwrap();
    let (first, by, ms_left) = shown(&rig).expect("the fade is one queue entry of its own");
    assert_eq!((by.as_deref(), ms_left), (Some(BY), 6_000), "who pressed it, and its own length");
    rig.run(48_000);
    let (_, _, later) = shown(&rig).expect("still the same entry a second in");
    assert!(later.abs_diff(5_000) < 5 && later < ms_left, "ms_left falls: {later} after {ms_left}");
    assert_eq!(rig.cmd(TransportCmd::Unfade), Ok(vec![TransportEvent::Changed]));
    assert_eq!(rig.info().queue, vec![], "an unfade takes the entry off the queue");
    assert_eq!(rig.info().pending, None);
    rig.run(24_000 + 400);
    rig.cmd(fade(Some(3_000))).unwrap();
    let (second, _, ms_left) = shown(&rig).expect("the second fade is in the queue too");
    assert!(second > first, "its id only grows: {second} after {first}");
    assert_eq!(ms_left, 3_000, "with its own length");
}

#[test]
fn stop_now_during_the_fade_ramps_50_ms_from_the_level_it_reached() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    rig.cmd(stop(StopWhen::Fade)).unwrap();
    rig.run(72_000); // 1.5 s of the 3 s: half gain
    let t = rig.t;
    let g0 = rig.audio_at(t - 1)[0].2;
    assert!((g0 - 0.5).abs() < 1e-2, "the fade reached {g0}");
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.run(3_000);
    let at = |dt: u64| rig.audio_at(t + dt);
    let start = at(0);
    assert!((start[0].2 - g0).abs() < 1e-2, "no jump: {start:?}");
    // a linear ramp from the level reached to silence: 50 ms scaled by that level (half a 50 ms ramp here)
    let half = at(600)[0].2;
    assert!((half - g0 * 0.5).abs() < 1e-2, "a linear 50 ms ramp from {g0}: {half}");
    assert_eq!(at(1200), vec![], "silent after that ramp");
    let stopped = rig.marker_times(TransportEvent::Stopped);
    assert_eq!(stopped.len(), 1);
    assert!(stopped[0].abs_diff(t + 1200) <= 1, "stopped {stopped:?}");
    assert_eq!(rig.info().state, TransportState::Stopped);
}

#[test]
fn a_fade_out_while_stopped_or_counting_in_is_not_playing() {
    let mut rig = Rig::new(grid_catalog());
    rig.run(1280);
    assert_eq!(rig.cmd(stop(StopWhen::Fade)), Err(ErrorCode::NotPlaying));
    rig.run(1280);
    assert_eq!(rig.info().state, TransportState::Stopped);
    assert_eq!(rig.info().pending, None);
    // the count-in is not playing (as for jump and loop)
    let mut rig = Rig::new(fixture_catalog());
    rig.cmd(select("2026-11-29", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(1280);
    assert_eq!(rig.info().state, TransportState::CountIn);
    assert_eq!(rig.cmd(stop(StopWhen::Fade)), Err(ErrorCode::NotPlaying));
}

#[test]
fn stop_bar_and_section_end_start_the_ramp_on_that_line() {
    let mut rig = grid_playing_from("verse", 0); // pos = 384000 + t
    rig.run(50_048);
    rig.cmd(stop(StopWhen::Bar)).unwrap();
    // Position 434048: the next bar line is 480000, at engine time 96000.
    assert_eq!(rig.info().pending, Some(Pending::Stop { at_sample: 480_000 }));
    rig.run(100_000);
    assert_eq!(rig.audio_at(95_999), vec![(SongKey(0), 479_999, 1.0)]);
    assert_eq!(rig.audio_at(96_000)[0].1, 480_000);
    assert!(matches!(rig.runs().iter().find(|r| r.0 == 96_000).unwrap().1.fade, Fade::RampOut { from: 0.0, .. }));
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![96_000 + 2400]);

    let mut rig = grid_playing_from("verse", 0);
    rig.run(50_048);
    rig.cmd(stop(StopWhen::SectionEnd)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Stop { at_sample: 768_000 }));
    rig.run(390_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![384_000 + 2400]);
}

#[test]
fn jump_at_bar_splices_on_the_line_with_a_5_ms_equal_power_crossfade() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(50_048);
    rig.cmd(jump("tag", JumpAt::Bar)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Jump { section_id: "tag".into(), at_sample: 480_000 }));
    rig.run(100_000);
    let line = 96_000; // engine time of position 480000
    assert_eq!(rig.audio_at(line - 1), vec![(SongKey(0), 479_999, 1.0)]);
    for dt in 0..240 {
        let audio = rig.audio_at(line + dt);
        assert_eq!(audio.len(), 2, "old and new side during the crossfade");
        let old = audio.iter().find(|a| a.1 == 480_000 + dt).expect("old side keeps going");
        let new = audio.iter().find(|a| a.1 == 1_152_000 + dt).expect("new side starts at the section start");
        assert!((gain_sum_sq(&audio) - 1.0).abs() < 1e-3, "equal power at +{dt}: {audio:?}");
        if dt == 0 {
            assert_eq!((old.2, new.2), (1.0, 0.0));
        }
    }
    assert_eq!(rig.audio_at(line + 240), vec![(SongKey(0), 1_152_240, 1.0)], "5 ms = 240 samples");
    assert_eq!(rig.marker_times(TransportEvent::SectionStart { song: SongKey(0), index: 3 }), vec![line]);
    assert_eq!(rig.info().section_id.as_deref(), Some("bridge"), "tag is short; we are past it");
}

#[test]
fn render_plans_for_blocks_that_straddle_a_splice_continue_the_fade_exactly() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(50_048);
    rig.cmd(jump("chorus", JumpAt::Bar)).unwrap();
    rig.run(100_000);
    // The line at 96000 is frame 0 of block 750; the 240-sample crossfade runs through block 751.
    let block = |start: u64| &rig.plans.iter().find(|(t, _)| *t == start).unwrap().1;
    let first = block(96_000);
    let second = block(96_128);
    assert_eq!(first.runs.len(), 2);
    let side = |p: &RenderPlan, out: bool| {
        *p.runs.iter().find(|r| matches!(r.fade, Fade::EqualPowerOut { .. }) == out).unwrap()
    };
    let (in1, in2) = (side(first, false), side(second, false));
    let (out1, out2) = (side(first, true), side(second, true));
    let to_from = |a: Fade, b: Fade| match (a, b) {
        (Fade::EqualPowerIn { to, .. }, Fade::EqualPowerIn { from, .. }) => (to, from),
        (Fade::EqualPowerOut { to, .. }, Fade::EqualPowerOut { from, .. }) => (to, from),
        _ => panic!("{a:?} {b:?}"),
    };
    let (a, b) = to_from(in1.fade, in2.fade);
    assert_eq!(a, b, "the new side's progress continues across the block boundary");
    let (a, b) = to_from(out1.fade, out2.fade);
    assert_eq!(a, b);
    assert_eq!((in2.position, out2.position), (768_000 + 128, 480_000 + 128));
    assert_eq!(in2.len, 112);
    assert!(second.runs.iter().any(|r| r.fade == Fade::Unity && r.frame == 112 && r.position == 768_240));
}

#[test]
fn a_command_less_than_one_block_before_the_line_takes_the_following_line() {
    // From "bridge" (1200100, off the grid) the next bar line is 1248000, 47900 samples ahead at play.
    let mut rig = grid_playing_from("bridge", 0);
    rig.run(373 * 128); // 156 samples before the line: this line
    rig.cmd(jump("verse", JumpAt::Bar)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Jump { section_id: "verse".into(), at_sample: 1_248_000 }));

    let mut rig = grid_playing_from("bridge", 0);
    rig.run(374 * 128); // 28 samples before the line: the following line
    rig.cmd(jump("verse", JumpAt::Bar)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Jump { section_id: "verse".into(), at_sample: 1_344_000 }));
    rig.cmd(jump("verse", JumpAt::Beat)).unwrap();
    assert_eq!(
        rig.info().pending,
        Some(Pending::Jump { section_id: "verse".into(), at_sample: 1_272_000 }),
        "the following beat line; the last command wins"
    );
    rig.run(80_000);
    let t = 374 * 128 + (1_272_000 - 1_200_100 - 374 * 128);
    assert!(rig.audio_at(t as u64).iter().any(|a| a.1 == 384_000), "landed on verse at the beat line");
}

#[test]
fn jump_now_splices_at_once_and_lands_exactly_on_an_off_grid_section_start() {
    let mut rig = grid_playing_from("intro", 0);
    rig.run(1280);
    rig.cmd(jump("bridge", JumpAt::Now)).unwrap();
    rig.run(1280);
    let audio = rig.audio_at(1280);
    assert!(audio.contains(&(SongKey(0), 1_200_100, 0.0)), "{audio:?}");
    assert_eq!(rig.audio_at(1280 + 240), vec![(SongKey(0), 1_200_340, 1.0)]);
}

#[test]
fn a_loop_repeats_its_section_at_end_sample_exactly_even_off_the_grid() {
    let mut rig = grid_playing_from("chorus", 0); // pos = 768000 + t
    rig.run(1280);
    rig.cmd(looping("tag", true)).unwrap();
    assert_eq!(rig.info().state, TransportState::Looping);
    assert_eq!(rig.info().pending, Some(Pending::Loop { section_id: "tag".into(), at_sample: 1_200_100 }));
    // tag ends at 1200100 (engine 432100) and is 48100 long: it repeats at 480200 and 528300.
    rig.run(540_000);
    assert_eq!(rig.audio_at(432_099), vec![(SongKey(0), 1_200_099, 1.0)]);
    assert!(rig.audio_at(432_100).contains(&(SongKey(0), 1_152_000, 0.0)));
    let tag_starts = rig.marker_times(TransportEvent::SectionStart { song: SongKey(0), index: 3 });
    assert_eq!(tag_starts, vec![384_000, 432_100, 480_200, 528_300], "a cue on every pass");
    rig.cmd(looping("tag", false)).unwrap();
    rig.run(60_000);
    assert_eq!(rig.info().state, TransportState::Playing);
    assert_eq!(rig.info().section_id.as_deref(), Some("bridge"), "loop off plays on");

    // The current section: it repeats at its end; the bar line before that end does not splice.
    let mut rig = grid_playing_from("chorus", 0);
    rig.run(1280); // the next bar line is 864000 (engine 96000); chorus ends at 1152000 (engine 384000)
    rig.cmd(looping("chorus", true)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Loop { section_id: "chorus".into(), at_sample: 1_152_000 }));
    rig.run(400_000);
}

#[test]
fn a_loop_on_a_section_already_passed_jumps_back_at_the_next_bar_then_repeats_until_off() {
    let mut rig = grid_playing_from("chorus", 0); // pos = 768000 + t; tag (1152000..1200100) played at engine 384000
    rig.run_to(450_048); // position 1218048, in the bridge: tag is behind the playhead
    rig.cmd(looping("tag", true)).unwrap();
    // CORE-API 11 (2026-11-27): looping from the call; the jump back waits for the next bar line, 1248000.
    assert_eq!(rig.info().state, TransportState::Looping);
    assert_eq!(rig.info().pending, Some(Pending::Jump { section_id: "tag".into(), at_sample: 1_248_000 }));
    rig.run_to(500_000);
    // The splice of jump at: bar, at engine 480000: 5 ms equal power, sample exact on the line.
    let line = 480_000;
    assert_eq!(rig.audio_at(line - 1), vec![(SongKey(0), 1_247_999, 1.0)], "plays on until the bar line");
    for dt in 0..240 {
        let audio = rig.audio_at(line + dt);
        assert_eq!(audio.len(), 2, "old and new side during the crossfade");
        assert!(audio.iter().any(|a| a.1 == 1_248_000 + dt), "old side keeps going: {audio:?}");
        assert!(audio.iter().any(|a| a.1 == 1_152_000 + dt), "new side starts at the tag's start: {audio:?}");
        assert!((gain_sum_sq(&audio) - 1.0).abs() < 1e-3, "equal power at +{dt}: {audio:?}");
    }
    assert_eq!(rig.audio_at(line + 240), vec![(SongKey(0), 1_152_240, 1.0)]);
    assert_eq!(rig.info().state, TransportState::Looping);
    assert_eq!(rig.info().pending, Some(Pending::Loop { section_id: "tag".into(), at_sample: 1_200_100 }));
    // tag is 48100 long: it wraps at its end, engine 528100 and 576200.
    rig.run_to(600_000);
    assert_eq!(rig.audio_at(528_099), vec![(SongKey(0), 1_200_099, 1.0)]);
    assert!(rig.audio_at(528_100).contains(&(SongKey(0), 1_152_000, 0.0)));
    let tag_starts = rig.marker_times(TransportEvent::SectionStart { song: SongKey(0), index: 3 });
    assert_eq!(tag_starts, vec![384_000, 480_000, 528_100, 576_200]);
    rig.cmd(looping("tag", false)).unwrap();
    rig.run(60_000);
    assert_eq!(rig.info().state, TransportState::Playing);
    assert_eq!(rig.info().section_id.as_deref(), Some("bridge"), "loop off plays on");

    // Loop off before the splice cancels the jump back the loop queued: no splice, the song plays on.
    let mut rig = grid_playing_from("chorus", 0);
    rig.run_to(450_048);
    rig.cmd(looping("tag", true)).unwrap();
    rig.run_to(460_032);
    rig.cmd(looping("tag", false)).unwrap();
    assert_eq!(rig.info().pending, None);
    assert_eq!(rig.info().state, TransportState::Playing);
    rig.run_to(500_000);
    assert_eq!(rig.audio_at(480_000), vec![(SongKey(0), 1_248_000, 1.0)], "plays on through the bar line");

    // Only that jump: a jump the leader queued with transport.jump stays.
    let mut rig = grid_playing_from("chorus", 0);
    rig.run_to(450_048);
    rig.cmd(looping("tag", true)).unwrap();
    rig.cmd(jump("tag", JumpAt::Bar)).unwrap();
    rig.cmd(looping("tag", false)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Jump { section_id: "tag".into(), at_sample: 1_248_000 }));
    rig.run_to(500_000);
    assert_eq!(rig.info().state, TransportState::Playing, "the jump lands; no loop");
}

#[test]
fn the_jump_back_is_the_one_pending_action_and_the_latest_loop_vamp_or_stop_wins() {
    // Each case: playing from chorus (pos = 768000 + t), at position 1218048 in the bridge, loop on the passed tag
    // queues a jump back at the bar line 1248000 (engine 480000).
    let at_bridge = || {
        let mut rig = grid_playing_from("chorus", 0);
        rig.run_to(450_048);
        rig
    };
    // A later loop on the current section replaces the jump back: no jump; the bridge loops at its end.
    let mut rig = at_bridge();
    rig.cmd(looping("tag", true)).unwrap();
    rig.cmd(looping("bridge", true)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Loop { section_id: "bridge".into(), at_sample: 1_536_000 }));
    rig.run_to(780_000); // the bridge ends at 1536000, engine 768000
    assert_eq!(rig.audio_at(480_000), vec![(SongKey(0), 1_248_000, 1.0)]);
    assert!(rig.audio_at(768_000).contains(&(SongKey(0), 1_200_100, 0.0)), "the bridge repeats");
    assert_eq!(rig.info().state, TransportState::Looping);

    // A later loop on another passed section: a new jump back, to it.
    let mut rig = at_bridge();
    rig.cmd(looping("tag", true)).unwrap();
    rig.cmd(looping("verse", true)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Jump { section_id: "verse".into(), at_sample: 1_248_000 }));
    rig.run_to(500_000);
    assert_eq!(rig.audio_at(480_000 + 240), vec![(SongKey(0), 384_240, 1.0)]);
    assert_eq!(rig.info().state, TransportState::Looping);
    assert_eq!(rig.info().pending, Some(Pending::Loop { section_id: "verse".into(), at_sample: 768_000 }));

    // Vamp on replaces it too: no jump; the vamp repeats the current section.
    let mut rig = at_bridge();
    rig.cmd(looping("tag", true)).unwrap();
    rig.cmd(TransportCmd::Vamp(TransportVamp { on: true })).unwrap();
    assert_eq!(rig.info().state, TransportState::Vamping);
    assert_eq!(rig.info().pending, Some(Pending::Loop { section_id: "bridge".into(), at_sample: 1_536_000 }));
    rig.run_to(500_000);

    // The jump back replaces a pending stop (the latest command wins).
    let mut rig = at_bridge();
    rig.cmd(stop(StopWhen::Bar)).unwrap();
    rig.cmd(looping("tag", true)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Jump { section_id: "tag".into(), at_sample: 1_248_000 }));
    rig.run_to(500_000);
    assert!(rig.marker_times(TransportEvent::Stopped).is_empty(), "the stop was replaced");
    assert_eq!(rig.info().state, TransportState::Looping);
}

#[test]
fn vamp_repeats_the_current_section_and_off_exits_at_its_end() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(1280);
    rig.cmd(TransportCmd::Vamp(TransportVamp { on: true })).unwrap();
    assert_eq!(rig.info().state, TransportState::Vamping);
    assert_eq!(rig.info().pending, Some(Pending::Loop { section_id: "verse".into(), at_sample: 768_000 }));
    rig.run(400_000); // verse ends at engine 384000: back to 384000
    assert_eq!(rig.audio_at(384_000 + 240), vec![(SongKey(0), 384_240, 1.0)]);
    rig.cmd(TransportCmd::Vamp(TransportVamp { on: false })).unwrap();
    assert_eq!(rig.info().state, TransportState::Vamping, "vamping until the section ends");
    assert_eq!(rig.info().pending, Some(Pending::VampExit { section_id: "verse".into(), at_sample: 768_000 }));
    rig.run(400_000);
    assert_eq!(rig.audio_at(768_000), vec![(SongKey(0), 768_000, 1.0)], "exits into the chorus");
    assert_eq!(rig.info().state, TransportState::Playing);
}

#[test]
fn a_jump_or_stop_past_a_looping_end_acts_at_the_loop_end() {
    let mut rig = grid_playing_from("tag", 0); // tag 1152000..1200100, off-grid end
    rig.run(1280);
    rig.cmd(looping("tag", true)).unwrap();
    rig.run(46_080); // 1920 samples before the loop end; the next bar line (1248000) is past it
    rig.cmd(stop(StopWhen::Bar)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Stop { at_sample: 1_200_100 }));
    rig.run(10_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![48_100 + 2400]);
}

#[test]
fn jump_loop_and_vamp_answer_not_playing_unless_playing() {
    let mut rig = Rig::new(fixture_catalog());
    assert_eq!(rig.cmd(jump("intro", JumpAt::Bar)), Err(ErrorCode::NotPlaying));
    assert_eq!(rig.cmd(looping("intro", true)), Err(ErrorCode::NotPlaying));
    assert_eq!(rig.cmd(TransportCmd::Vamp(TransportVamp { on: true })), Err(ErrorCode::NotPlaying));
    rig.cmd(select("2026-11-29", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(1280);
    assert_eq!(rig.info().state, TransportState::CountIn);
    assert_eq!(rig.cmd(jump("intro", JumpAt::Bar)), Err(ErrorCode::NotPlaying), "the count-in is not playing");
    rig.run(200_000);
    assert_eq!(rig.cmd(jump("nope", JumpAt::Bar)), Err(ErrorCode::NotFound));
    assert_eq!(rig.cmd(looping("nope", true)), Err(ErrorCode::NotFound));
    assert!(rig.cmd(jump("bridge", JumpAt::Bar)).is_ok());
}

#[test]
fn play_and_cue_answer_busy_while_playing_and_not_found_for_unknown_ids() {
    let mut rig = Rig::new(fixture_catalog());
    assert_eq!(rig.cmd(play()), Err(ErrorCode::NotFound), "nothing to play");
    assert_eq!(rig.cmd(cue("nope", None)), Err(ErrorCode::NotFound));
    assert_eq!(rig.cmd(cue("gentle-hill", Some("nope"))), Err(ErrorCode::NotFound));
    assert_eq!(rig.cmd(select("nope", 0)), Err(ErrorCode::NotFound));
    assert_eq!(rig.cmd(select("2026-11-29", 2)), Err(ErrorCode::NotFound), "index past the end");
    assert_eq!(rig.cmd(TransportCmd::Next), Err(ErrorCode::NotFound), "no setlist loaded");
    rig.cmd(cue("gentle-hill", None)).unwrap();
    assert_eq!(
        rig.cmd(TransportCmd::Play(TransportPlay { from_section: Some("nope".into()) })),
        Err(ErrorCode::NotFound)
    );
    rig.cmd(play()).unwrap();
    rig.run(1280);
    assert_eq!(rig.cmd(play()), Err(ErrorCode::Busy));
    assert_eq!(rig.cmd(cue("paper-boats", None)), Err(ErrorCode::Busy));
    assert_eq!(rig.info().by.as_deref(), Some(BY));
}

#[test]
fn setlist_changes_while_playing_only_set_the_next_item() {
    let mut rig = Rig::new(fixture_catalog());
    rig.cmd(select("2026-11-29", 0)).unwrap();
    assert_eq!(rig.cmd(TransportCmd::Prev), Err(ErrorCode::NotFound), "no item before 0");
    rig.cmd(play()).unwrap();
    rig.run(200_000);
    rig.cmd(select("2026-11-29", 1)).unwrap();
    rig.run(1280);
    let info = rig.info();
    assert_eq!((info.state, info.index, info.song_id.as_deref()), (TransportState::Playing, Some(0), Some("gentle-hill")));
    let next = Pending::NextItem { index: 1, item_id: "i2".into(), song_id: "paper-boats".into() };
    assert_eq!(info.pending, Some(next));
    assert!(rig.runs().iter().all(|r| r.1.song == SongKey(0)), "never cuts the song");
    assert_eq!(rig.cmd(TransportCmd::Next), Err(ErrorCode::NotFound), "already at the last item");
    rig.cmd(TransportCmd::Prev).unwrap();
    let back = Pending::NextItem { index: 0, item_id: "i1".into(), song_id: "gentle-hill".into() };
    assert_eq!(rig.info().pending, Some(back));
    rig.cmd(TransportCmd::Next).unwrap();
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.run(5000);
    let info = rig.info();
    assert_eq!((info.state, info.index, info.song_id.as_deref()), (TransportState::Stopped, Some(1), Some("paper-boats")));
    assert_eq!(info.position, 48_000, "item 1 starts at its intro");
}

#[test]
fn auto_next_starts_the_next_item_when_the_song_ends_and_stop_waits_for_play() {
    let short = song("short", 0, &[(0, 120.0, 4, 4)], 192_000, &[("all", SectionKind::Verse, 0, 192_000)]);
    let list = setlist(
        "set",
        vec![
            item("short", 0, None, Transition::AutoNext),
            item("grid", 0, Some("verse"), Transition::Stop),
            item("short", 1, None, Transition::Stop),
        ],
    );
    let mut rig = Rig::new(catalog(vec![short, grid_song("grid")], vec![list]));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(200_000);
    assert_eq!(rig.audio_at(191_999), vec![(SongKey(0), 191_999, 1.0)]);
    assert_eq!(rig.audio_at(192_000), vec![(SongKey(1), 384_000, 1.0)], "item 1 starts on the same sample");
    assert_eq!(rig.marker_times(TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) }), vec![192_000]);
    assert!(rig.marker_times(TransportEvent::Stopped).is_empty());
    assert_eq!(rig.info().index, Some(1));
    // Item 1 (transition stop) plays to the song end, then waits on item 2.
    rig.run(3_840_000 - 384_000 + 10_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![192_000 + 3_840_000 - 384_000]);
    let info = rig.info();
    assert_eq!((info.state, info.index), (TransportState::Stopped, Some(2)));
    let t = rig.t;
    rig.cmd(play()).unwrap();
    rig.run(200_000);
    assert_eq!(rig.clicks().iter().filter(|c| c.0 >= t).count(), 4, "item 2 has its own count-in");
}

#[test]
fn stop_during_a_splice_ramps_from_the_current_gain_without_a_jump() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(1280);
    rig.cmd(jump("chorus", JumpAt::Now)).unwrap();
    rig.run(128); // the new side is 128/240 faded in
    let before = rig.audio_at(rig.t - 1);
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.run(3000);
    let after = rig.audio_at(1408);
    let new_before = before.iter().find(|a| a.1 >= 768_000).unwrap();
    let new_after = after.iter().find(|a| a.1 >= 768_000).unwrap();
    assert_eq!(new_after.1, new_before.1 + 1);
    assert!((new_after.2 - new_before.2).abs() < 0.01, "no jump: {new_before:?} -> {new_after:?}");
    assert_eq!(rig.audio_at(1408 + 2399), vec![]);
}

#[test]
fn a_new_catalog_finds_the_playing_song_again_by_id() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(1280);
    rig.cmd(jump("chorus", JumpAt::Bar)).unwrap();
    // The same songs in the other order: "grid" is now key 1.
    rig.m.set_catalog(catalog(vec![grid_song("other"), grid_song("grid")], vec![]));
    rig.run(1280);
    assert_eq!(rig.audio_at(rig.t - 1), vec![(SongKey(1), 384_000 + 2559, 1.0)]);
    assert_eq!(rig.info().pending, Some(Pending::Jump { section_id: "chorus".into(), at_sample: 480_000 }));
    // A catalog without the playing song: it plays on to its end (playback never stops by itself).
    rig.m.set_catalog(catalog(vec![grid_song("other")], vec![]));
    rig.run(1280);
    assert_eq!(rig.info().song_id.as_deref(), Some("grid"));
    assert_eq!(rig.info().state, TransportState::Playing);
}

#[test]
fn a_row_moved_up_keeps_its_song_its_next_item_and_its_transition() {
    let list = setlist(
        "set",
        vec![
            item("a", 0, None, Transition::AutoNext),
            item("b", 0, None, Transition::Stop),
            item("c", 0, None, Transition::AutoNext),
        ],
    );
    let mut rig = Rig::new(three_rows(&list));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(100_000);
    // The desk moves row b (i2) above row a (i1) and saves: the playing item is row 1 now.
    rig.m.set_catalog(reordered(&list, &[1, 0, 2]));
    let info = rig.info();
    assert_eq!(
        (info.index, info.item_id.as_deref(), info.song_id.as_deref()),
        (Some(1), Some("i1"), Some("a")),
        "the playing row moved with its item"
    );
    // The song ends: its own row's auto_next starts the row after it, c (i3), and never b again.
    rig.run(100_000);
    let info = rig.info();
    assert_eq!((info.index, info.item_id.as_deref(), info.song_id.as_deref()), (Some(2), Some("i3"), Some("c")));
    assert_eq!(rig.marker_times(TransportEvent::SongStart { song: SongKey(2), setlist_index: Some(2) }), vec![192_000]);
    assert_eq!(song_starts(&rig), 2, "a and then c, never b");
}

#[test]
fn a_row_inserted_before_the_playing_one_changes_neither_that_row_nor_the_next_item() {
    let list = setlist("set", vec![item("a", 0, None, Transition::AutoNext), item("b", 0, None, Transition::Stop)]);
    let mut rig = Rig::new(three_rows(&list));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(100_000);
    // A new row goes above the playing one.
    let mut inserted = list.clone();
    let mut extra = item("c", 0, None, Transition::Stop);
    extra.id = "i9".into();
    inserted.items.insert(0, extra);
    rig.m.set_catalog(reordered(&inserted, &[0, 1, 2]));
    let info = rig.info();
    assert_eq!((info.index, info.item_id.as_deref(), info.song_id.as_deref()), (Some(1), Some("i1"), Some("a")));
    rig.run(100_000);
    let info = rig.info();
    assert_eq!(
        (info.index, info.item_id.as_deref(), info.song_id.as_deref()),
        (Some(2), Some("i2"), Some("b")),
        "the row after a, not the new one"
    );
}

#[test]
fn a_row_deleted_before_the_playing_one_keeps_that_row_and_its_transition() {
    let list = setlist(
        "set",
        vec![
            item("a", 0, None, Transition::Stop),
            item("b", 0, None, Transition::AutoNext),
            item("c", 0, None, Transition::Stop),
        ],
    );
    let mut rig = Rig::new(three_rows(&list));
    rig.cmd(select("set", 1)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(100_000);
    // The row above b goes: b is row 0 and c is still the row after it.
    rig.m.set_catalog(reordered(&list, &[1, 2]));
    let info = rig.info();
    assert_eq!((info.index, info.item_id.as_deref(), info.song_id.as_deref()), (Some(0), Some("i2"), Some("b")));
    rig.run(100_000);
    let info = rig.info();
    assert_eq!((info.index, info.item_id.as_deref(), info.song_id.as_deref()), (Some(1), Some("i3"), Some("c")));
    assert_eq!(rig.marker_times(TransportEvent::SongStart { song: SongKey(2), setlist_index: Some(1) }), vec![192_000]);
}

#[test]
fn the_same_song_twice_in_one_list_keeps_the_row_that_plays() {
    // Two rows of the same song that do different things at their end, and b after them.
    let list = setlist(
        "set",
        vec![
            item("a", 0, None, Transition::Stop),
            item("a", 0, None, Transition::AutoNext),
            item("b", 0, None, Transition::Stop),
        ],
    );
    let mut rig = Rig::new(three_rows(&list));
    rig.cmd(select("set", 1)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(100_000);
    // The rows move: the playing row (i2) is row 0, b (i3) is the row after it, and the other a (i1) is last.
    rig.m.set_catalog(reordered(&list, &[1, 2, 0]));
    let info = rig.info();
    assert_eq!((info.index, info.item_id.as_deref(), info.song_id.as_deref()), (Some(0), Some("i2"), Some("a")));
    rig.run(100_000);
    let info = rig.info();
    assert_eq!(
        (info.index, info.item_id.as_deref(), info.song_id.as_deref()),
        (Some(1), Some("i3"), Some("b")),
        "i2's auto_next starts b, never the other row of a"
    );
}

#[test]
fn a_deleted_playing_item_plays_to_its_end_then_the_row_after_it_is_ready_and_nothing_starts() {
    let list = setlist(
        "set",
        vec![
            item("a", 0, None, Transition::Stop),
            item("b", 0, None, Transition::AutoNext),
            item("c", 0, None, Transition::Stop),
        ],
    );
    let mut rig = Rig::new(three_rows(&list));
    rig.cmd(select("set", 1)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(100_000);
    // The desk deletes the playing row b and saves: b's song plays on to its end.
    rig.m.set_catalog(reordered(&list, &[0, 2]));
    let info = rig.info();
    assert_eq!(
        (info.state, info.song_id.as_deref(), info.item_id.as_deref()),
        (TransportState::Playing, Some("b"), None),
        "the row is gone, so there is no item to name"
    );
    rig.run(100_000);
    let info = rig.info();
    assert_eq!(
        (info.state, info.index, info.item_id.as_deref(), info.song_id.as_deref()),
        (TransportState::Stopped, Some(1), Some("i3"), Some("c")),
        "c is the item after b and waits for play"
    );
    assert_eq!(song_starts(&rig), 1, "b's auto_next went with its row: c is ready, not started");
}

#[test]
fn a_deleted_current_row_falls_to_the_next_surviving_row_else_the_previous() {
    let list = setlist(
        "set",
        vec![
            item("a", 0, None, Transition::Stop),
            item("b", 0, None, Transition::Stop),
            item("c", 0, None, Transition::Stop),
        ],
    );
    let mut rig = Rig::new(three_rows(&list));
    rig.cmd(select("set", 1)).unwrap();
    // b goes while stopped: c is the row after it.
    rig.m.set_catalog(reordered(&list, &[0, 2]));
    let info = rig.info();
    assert_eq!((info.index, info.item_id.as_deref(), info.song_id.as_deref()), (Some(1), Some("i3"), Some("c")));
    // The last row goes: the row before it is the current item.
    rig.m.set_catalog(reordered(&list, &[0]));
    let info = rig.info();
    assert_eq!((info.index, info.item_id.as_deref(), info.song_id.as_deref()), (Some(0), Some("i1"), Some("a")));
    // And with nothing left there is no item at all.
    rig.m.set_catalog(reordered(&list, &[]));
    let info = rig.info();
    assert_eq!((info.index, info.item_id.as_deref(), info.song_id.as_deref()), (None, None, None));
}

#[test]
fn select_by_item_id_plays_that_item() {
    let list = setlist("set", vec![item("a", 0, None, Transition::Stop), item("b", 0, None, Transition::Stop)]);
    let mut rig = Rig::new(three_rows(&list));
    rig.cmd(select_item("set", "i2")).unwrap();
    let info = rig.info();
    assert_eq!((info.index, info.item_id.as_deref(), info.song_id.as_deref()), (Some(1), Some("i2"), Some("b")));
    rig.cmd(play()).unwrap();
    rig.run(1000);
    assert_eq!(rig.info().song_id.as_deref(), Some("b"));
    assert_eq!(rig.cmd(select_item("set", "nope")), Err(ErrorCode::NotFound));
}

#[test]
fn select_takes_exactly_one_of_index_and_item_id() {
    let list = setlist("set", vec![item("a", 0, None, Transition::Stop)]);
    let mut rig = Rig::new(three_rows(&list));
    let both = |index, item_id: Option<&str>| {
        TransportCmd::Select(SetlistSelect {
            setlist_id: "set".into(),
            index,
            item_id: item_id.map(str::to_string),
        })
    };
    assert_eq!(rig.cmd(both(Some(0), Some("i1"))), Err(ErrorCode::BadMessage));
    assert_eq!(rig.cmd(both(None, None)), Err(ErrorCode::BadMessage));
    assert_eq!(rig.cmd(both(None, Some("i1"))), Ok(vec![TransportEvent::Changed]), "one of the two is enough");
}

/// A small deterministic random source (no dependency).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n.max(1)
    }
}

#[test]
fn no_command_in_any_state_panics_and_every_plan_stays_in_its_block() {
    let tiny = song("tiny", 10, &[(10, 300.0, 1, 16)], 30_000, &[("a", SectionKind::Tag, 10, 11), ("b", SectionKind::Vamp, 11, 30_000)]);
    let mut arranged_row = item("arr", 2, Some("tag"), Transition::Crossfade);
    arranged_row.arrangement_id = Some("ab".into());
    let list = setlist(
        "set",
        vec![
            item("grid", 2, Some("tag"), Transition::Crossfade),
            arranged_row,
            item_full("tiny", Transition::Overlap, Some(500), None),
            item("missing", 0, None, Transition::AutoNext),
            item_full("gentle-hill", Transition::AutoNext, None, Some("chorus")),
        ],
    );
    let blocks = vec![blk("b1", "tag"), blk("b2", "outro"), blk("b3", "verse")];
    let arranged_song = arranged(grid_song("arr"), "ab", blocks);
    // The arrangement edited, behind a song that sorts first.
    let edited = arranged(grid_song("arr"), "ab", vec![blk("b1", "tag"), blk("b3", "verse")]);
    let edited = catalog(
        vec![grid_song("0"), grid_song("grid"), edited, tiny.clone(), doc("song-valid.json")],
        vec![list.clone()],
    );
    let full = catalog(
        vec![grid_song("grid"), arranged_song.clone(), tiny.clone(), doc("song-valid.json")],
        vec![list.clone()],
    );
    let shuffled = catalog(vec![doc("song-valid.json"), grid_song("grid"), arranged_song], vec![list.clone()]);
    let empty = Arc::new(Catalog::default());
    // Re-imports of the first song: a longer one, and one that ends inside its verse.
    let resized = |length: u64, verse: u64| {
        let mut grid = grid_song("grid");
        grid.length_samples = length;
        grid.sections = vec![
            Section { start_sample: 0, end_sample: verse, ..grid.sections[1].clone() },
            Section { start_sample: verse, end_sample: length, ..grid.sections[5].clone() },
        ];
        let arr = arranged(grid_song("arr"), "ab", vec![blk("b1", "tag"), blk("b2", "outro"), blk("b3", "verse")]);
        catalog(vec![grid, arr, tiny.clone(), doc("song-valid.json")], vec![list.clone()])
    };
    let (longer, shorter) = (resized(5_000_000, 4_200_000), resized(500_000, 400_000));
    let catalogs = [full.clone(), shuffled, empty, edited, longer, shorter];
    let longest = catalogs.iter().flat_map(|c| c.songs.iter()).map(|s| s.timeline.length()).max().expect("songs");
    let sections = ["intro", "verse", "chorus", "tag", "bridge", "outro", "a", "b", "nope"];
    let songs = ["grid", "arr", "tiny", "gentle-hill", "nope"];
    let blocks = ["b1", "b2", "b3", "nope"];
    // The starts that began after a wait, and those whose audio never came; those whose answer the mirror never got, and
    // the saves that reached the audio thread right after the answer.
    let (mut waited, mut late, mut lost, mut raced) = (0, 0, 0, 0);
    for seed in 0..40u64 {
        let mut rng = Lcg(seed);
        let (mut loaded, mut waits) = (true, false);
        let mut m = TransportMachine::new(full.clone(), BLOCK);
        let mut mirror = Mirror { m: m.clone(), told: VecDeque::new(), astray: false };
        cues_with(&mut m, &full);
        cues_with(&mut mirror.m, &full);
        // The blocks until the snapshot that makes up for a lost answer is sent: its ring may still hold the last one.
        let mut snapshot: Option<u64> = None;
        let mut t = 0u64;
        for _ in 0..400 {
            let sec = sections[rng.next(9) as usize].to_string();
            let cmd = match rng.next(20) {
                0 => TransportCmd::Play(TransportPlay { from_section: (rng.next(3) == 0).then(|| sec.clone()) }),
                1 => TransportCmd::Cue(TransportCue {
                    song_id: songs[rng.next(4) as usize].into(),
                    from_section: (rng.next(2) == 0).then(|| sec.clone()),
                }),
                2 => stop([StopWhen::Now, StopWhen::Bar, StopWhen::SectionEnd][rng.next(3) as usize]),
                3 | 4 => {
                    jump(&sec, [JumpAt::Bar, JumpAt::Beat, JumpAt::Now, JumpAt::SectionEnd][rng.next(4) as usize])
                }
                5 => looping(&sec, rng.next(3) != 0),
                6 => TransportCmd::Vamp(TransportVamp { on: rng.next(2) == 0 }),
                7 => select(["set", "nope"][rng.next(2) as usize], rng.next(5) as u32),
                8 => TransportCmd::Next,
                9 => TransportCmd::Prev,
                10 => {
                    let fade_ms = [None, Some(500), Some(15_000)][rng.next(3) as usize];
                    TransportCmd::GoNext(TransportGoNext { fade_ms })
                }
                // Arrangements: a jump to a block and a seek in arrangement time (CORE-API 11, 2026-11-30 phase 5).
                11 => jump_block(blocks[rng.next(4) as usize], [JumpAt::Bar, JumpAt::Now][rng.next(2) as usize]),
                12 => seek_arr(rng.next(5) as u64 * 96_000),
                // The click on its own, also while a start waits for its bar line: a change of grid moves the start
                // with it (CORE-API 11, 2026-11-30 player phase 3).
                13 => TransportCmd::Click(TransportClick {
                    on: rng.next(4) != 0,
                    bpm: [None, Some(20.0), Some(300.0)][rng.next(3) as usize],
                    beats: [None, Some(2), Some(12)][rng.next(3) as usize],
                }),
                14 => fade([Some(500), Some(15_000), None][rng.next(3) as usize]),
                15 => TransportCmd::Unfade,
                16 => TransportCmd::Repeat(TransportRepeat {
                    mode: [RepeatMode::Keep, RepeatMode::Once, RepeatMode::Off][rng.next(3) as usize],
                    section_id: (rng.next(2) == 0).then(|| sec.clone()),
                }),
                17 => seek(rng.next(4_500_000)),
                _ => {
                    mirror.save(&mut m, &catalogs[rng.next(6) as usize]);
                    continue;
                }
            };
            let answer = m.apply(&cmd, BY, t);
            mirror.told.push_back(Told::Command(cmd, t, answer));
            let _ = m.info();
            // The pages of a start come now, or not for a while.
            loaded = if loaded { rng.next(4) != 0 } else { rng.next(8) == 0 };
            for _ in 0..rng.next(400) {
                let frames = [BLOCK, BLOCK, 64, 256, 1][rng.next(5) as usize];
                // The audio thread decides a transition due in this block; the mirror takes the same answer.
                if m.transition_due(t + frames as u64).is_some() {
                    let go = rng.next(8) != 0;
                    let started = m.decide_transition(go, t);
                    mirror.told.push_back(Told::Transition(go, t, started));
                }
                // And a start due in it, when its audio is loaded.
                let answered = loaded && m.start_due(t + frames as u64).is_some();
                if answered {
                    m.decide_start(t);
                    waited += waits as usize;
                    if rng.next(6) == 0 {
                        lost += 1;
                        mirror.told.push_back(Told::Lost);
                        snapshot = snapshot.or(Some(rng.next(3) * rng.next(40)));
                    } else {
                        mirror.told.push_back(Told::Start(t));
                    }
                }
                let plan = m.render(t, frames);
                check_plan(&plan, frames);
                late += plan.markers.iter().filter(|x| matches!(x.event, TransportEvent::StartLate { .. })).count();
                mirror.told.push_back(Told::Block(t, frames, Box::new((plan, m.info()))));
                snapshot = snapshot.and_then(|blocks| {
                    if blocks == 0 {
                        mirror.told.push_back(Told::Snapshot(Box::new(m.clone())));
                    }
                    blocks.checked_sub(1)
                });
                let began = answered && waits && m.waiting().is_none();
                t += frames as u64;
                // A save that was on its way when the start was answered never changes the song that has begun.
                if began && rng.next(4) != 0 {
                    raced += 1;
                    let place = |m: &TransportMachine| (m.info().state, m.info().song_id, m.info().position);
                    let before = place(&m);
                    mirror.save(&mut m, &catalogs[rng.next(6) as usize]);
                    assert_eq!(place(&m), before, "a save changed the start that has begun");
                }
                waits = m.waiting().is_some();
                // The mirror hears of it all later, and not at once.
                if rng.next(16) == 0 {
                    mirror.take(rng.next(mirror.told.len() as u64 + 1));
                }
            }
            if rng.next(50) == 0 {
                t += rng.next(1_000_000); // a gap: must not panic either
            }
            if rng.next(20) == 0 {
                stops_and_ends(&m, t, longest);
            }
        }
        stops_and_ends(&m, t, longest);
        mirror.told.extend(snapshot.map(|_| Told::Snapshot(Box::new(m.clone()))));
        mirror.take(u64::MAX);
        assert_eq!(m.info(), mirror.m.info(), "the mirror's transport differs in the end");
    }
    assert!(waited > 20 && late > 20, "starts that waited: {waited}, that were late: {late}");
    assert!(lost > 10 && raced > 10, "answers that were lost: {lost}, saves that raced one: {raced}");
}

/// What the audio thread did, in the order it did it: the reports wl-audio's control thread replays, and the blocks.
enum Told {
    Command(TransportCmd, u64, Result<AppliedEvents, ErrorCode>),
    Catalog(Arc<Catalog>),
    Transition(bool, u64, bool),
    Start(u64),
    /// A start's answer the report ring could not take.
    Lost,
    /// The whole machine, for what was lost.
    Snapshot(Box<TransportMachine>),
    Block(u64, u32, Box<(RenderPlan, TransportInfo)>),
}

/// The control thread's mirror (wl-audio): it hears later what the audio thread did.
struct Mirror {
    m: TransportMachine,
    told: VecDeque<Told>,
    /// An answer was lost and the snapshot has not come yet.
    astray: bool,
}

impl Mirror {
    /// A new catalog for the audio thread; the mirror hears of it like of everything else.
    fn save(&mut self, m: &mut TransportMachine, catalog: &Arc<Catalog>) {
        m.set_catalog(catalog.clone());
        cues_with(m, catalog);
        self.told.push_back(Told::Catalog(catalog.clone()));
    }

    /// Takes the next `count` things it was told. Unless it is astray it does what the audio thread did.
    fn take(&mut self, count: u64) {
        for _ in 0..count {
            let Some(told) = self.told.pop_front() else { return };
            match told {
                Told::Command(cmd, t, answer) => {
                    let mine = self.m.apply(&cmd, BY, t);
                    assert!(self.astray || mine == answer, "{cmd:?} answered differently: {mine:?}, {answer:?}");
                }
                Told::Catalog(catalog) => {
                    self.m.set_catalog(catalog.clone());
                    cues_with(&mut self.m, &catalog);
                }
                Told::Transition(go, t, started) => {
                    let mine = self.m.decide_transition(go, t);
                    assert!(self.astray || mine == started, "a transition answered differently");
                }
                Told::Start(t) => self.m.decide_start(t),
                Told::Lost => self.astray = true,
                Told::Snapshot(machine) => {
                    self.m = *machine;
                    self.astray = false;
                }
                Told::Block(t, frames, theirs) => {
                    let plan = self.m.render(t, frames);
                    check_plan(&plan, frames);
                    if !self.astray {
                        assert_eq!(theirs.0, plan, "the mirror's plan differs");
                        assert_eq!(theirs.1, self.m.info(), "the mirror's transport differs");
                    }
                }
            }
        }
    }
}

/// The spoken cues' words ride with the catalog, so both machines say the same (CORE-API 11, 2026-11-30 player phase 5).
fn cues_with(m: &mut TransportMachine, catalog: &Arc<Catalog>) {
    drop(m.set_cue_words(Some(Arc::new(CueWordTable::new(catalog, &[true; SLOTS])))));
}

/// From any state, on copies of the machine at engine time `now`: `stop now` silences everything within its 50 ms ramp
/// and a fade within its own length; and left alone, with nothing repeating, every song ends within its own length
/// (`longest`) and a transition's, whatever is queued.
fn stops_and_ends(m: &TransportMachine, now: u64, longest: u64) {
    for (cmd, len) in [(stop(StopWhen::Now), 0), (fade(Some(500)), 24_000)] {
        let mut m = m.clone();
        if m.apply(&cmd, BY, now).is_err() {
            continue; // a fade while nothing plays, or while one runs
        }
        let mut t = now;
        while t < now + len + 2_400 + 2 * BLOCK as u64 {
            assert!(m.transition_due(t + BLOCK as u64).is_none(), "{cmd:?} starts nothing");
            if m.start_due(t + BLOCK as u64).is_some() {
                m.decide_start(t);
            }
            let plan = m.render(t, BLOCK);
            for r in &plan.runs {
                assert!(t + (r.frame + r.len) as u64 <= now + len + 2_400, "{cmd:?} leaves {r:?} sounding");
            }
            t += BLOCK as u64;
        }
        assert_eq!(m.info().state, TransportState::Stopped, "{cmd:?}");
    }
    let mut m = m.clone();
    let _ = m.apply(&repeat(RepeatMode::Off), BY, now);
    let _ = m.apply(&vamp(false), BY, now);
    let mut t = now;
    // The last song start, or the last jump: from there a song has at most its own length left. A fade, a count-in or the
    // rest of the click's bar come on top.
    let mut since = now;
    while !matches!(m.info().state, TransportState::Stopped | TransportState::Click) {
        assert!(t - since <= longest + 720_000 + 400_000 + 144_000, "never ends: {:?}", m.info());
        let frames = 1024;
        if m.transition_due(t + frames as u64).is_some() {
            m.decide_transition(true, t);
        }
        // On copies made at an odd block no start ever finds its audio: each begins after its 3 s.
        if now / BLOCK as u64 % 2 == 0 && m.start_due(t + frames as u64).is_some() {
            m.decide_start(t);
        }
        let jumping = matches!(m.info().pending, Some(Pending::Jump { .. }));
        let plan = m.render(t, frames);
        check_plan(&plan, frames);
        let started = plan.markers.iter().any(|x| matches!(x.event, TransportEvent::SongStart { .. }));
        if started || (jumping && !matches!(m.info().pending, Some(Pending::Jump { .. }))) {
            since = t;
        }
        t += frames as u64;
    }
}

fn seek(position: u64) -> TransportCmd {
    TransportCmd::Seek(TransportSeek { position: Some(position), arr_position: None })
}

#[test]
fn seek_while_playing_lands_sample_exact_after_the_jump_splice() {
    let mut rig = grid_playing_from("verse", 0); // pos = 384000 + t
    rig.run(1280);
    rig.cmd(seek(1_000_000)).unwrap();
    let now = rig.t;
    rig.run(1280);
    // At once, with the splice of `transport.jump {at: now}`: the old side keeps going, the new one starts at the
    // position, and 5 ms of equal-power crossfade join them.
    let audio = rig.audio_at(now);
    assert_eq!(audio.len(), 2, "old and new side during the crossfade: {audio:?}");
    assert!(audio.iter().any(|a| a.1 == 384_000 + now), "old side keeps going: {audio:?}");
    assert!(audio.iter().any(|a| a.1 == 1_000_000), "new side starts at the position: {audio:?}");
    assert!((gain_sum_sq(&audio) - 1.0).abs() < 1e-3, "equal power: {audio:?}");
    assert_eq!(rig.audio_at(now + 240), vec![(SongKey(0), 1_000_240, 1.0)], "5 ms = 240 samples");
    let info = rig.info();
    assert_eq!((info.state, info.position, info.section_id.as_deref()), (TransportState::Playing, 1_000_000 + 1280, Some("chorus")));
    assert_eq!(info.pending, None, "a seek is not queued for later");
}

#[test]
fn seek_past_the_song_clamps_to_its_length() {
    let mut rig = grid_playing_from("verse", 0); // the grid song is 3840000 samples long
    rig.run(1280);
    rig.cmd(seek(3_840_000 + 50_000)).unwrap();
    let now = rig.t;
    rig.run(10_000);
    // The target is the song's end: no new side ever plays, the old one fades out, and the song ends there.
    assert!(rig.runs().iter().all(|(_, r)| r.position + r.len as u64 <= 3_840_000));
    assert_eq!(rig.audio_at(now + 240), vec![], "silence past the song's end");
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![now]);
    assert_eq!(rig.info().state, TransportState::Stopped);
}

#[test]
fn seek_answers_not_playing_unless_playing() {
    let mut rig = Rig::new(grid_catalog());
    assert_eq!(rig.cmd(seek(100_000)), Err(ErrorCode::NotPlaying));
    let mut rig = Rig::new(fixture_catalog());
    rig.cmd(select("2026-11-29", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(1280);
    assert_eq!(rig.info().state, TransportState::CountIn);
    assert_eq!(rig.cmd(seek(100_000)), Err(ErrorCode::NotPlaying), "the count-in is not playing");
}

#[test]
fn seek_cancels_a_pending_jump() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(50_048);
    rig.cmd(jump("tag", JumpAt::Bar)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Jump { section_id: "tag".into(), at_sample: 480_000 }));
    rig.cmd(seek(900_000)).unwrap();
    assert_eq!(rig.info().pending, None);
    let now = rig.t;
    rig.run(100_000);
    assert_eq!(rig.audio_at(96_000), vec![(SongKey(0), 900_000 + (96_000 - now), 1.0)], "the bar line passes by");
}

#[test]
fn a_seek_keeps_a_loop_only_when_it_lands_inside_the_section() {
    // A loop on the tag (1152000..1200100).
    let mut rig = grid_playing_from("chorus", 0); // pos = 768000 + t
    rig.run(1280);
    rig.cmd(looping("tag", true)).unwrap();
    rig.cmd(seek(1_180_000)).unwrap();
    rig.run(30_000);
    assert_eq!(rig.info().state, TransportState::Looping, "inside the looped section");
    assert_eq!(rig.audio_at(1280 + 240), vec![(SongKey(0), 1_180_240, 1.0)]);
    // The tag ends 20100 samples after the seek: it repeats there (engine 21380), then every 48100.
    assert!(rig.audio_at(21_380).contains(&(SongKey(0), 1_152_000, 0.0)), "{:?}", rig.audio_at(21_380));
    assert_eq!(rig.info().pending, Some(Pending::Loop { section_id: "tag".into(), at_sample: 1_200_100 }));

    // Outside it: the loop ends and play goes on from the position.
    let mut rig = grid_playing_from("chorus", 0);
    rig.run(1280);
    rig.cmd(looping("tag", true)).unwrap();
    rig.cmd(seek(500_000)).unwrap();
    rig.run(1280);
    let info = rig.info();
    assert_eq!((info.state, info.pending), (TransportState::Playing, None));
    assert_eq!(rig.audio_at(1280 + 240), vec![(SongKey(0), 500_240, 1.0)]);
}

fn repeat(mode: RepeatMode) -> TransportCmd {
    TransportCmd::Repeat(TransportRepeat { mode, section_id: None })
}

fn vamp(on: bool) -> TransportCmd {
    TransportCmd::Vamp(TransportVamp { on })
}

fn cancel(queue_id: u64) -> TransportCmd {
    TransportCmd::Cancel(TransportCancel { queue_id })
}

/// Who pressed a queue entry.
fn entry_by(entry: &QueueEntry) -> Option<&str> {
    match entry {
        QueueEntry::Jump { by, .. }
        | QueueEntry::Stop { by, .. }
        | QueueEntry::NextItem { by, .. }
        | QueueEntry::GoNext { by, .. }
        | QueueEntry::FadeOut { by, .. } => by.as_deref(),
    }
}

/// The whole bars a queue entry has left.
fn bars_left(entry: &QueueEntry) -> Option<i32> {
    match entry {
        QueueEntry::Jump { bars_left, .. }
        | QueueEntry::Stop { bars_left, .. }
        | QueueEntry::NextItem { bars_left, .. }
        | QueueEntry::GoNext { bars_left, .. }
        | QueueEntry::FadeOut { bars_left, .. } => *bars_left,
    }
}

#[test]
fn a_jump_at_section_end_splices_on_the_section_end_sample() {
    let mut rig = grid_playing_from("verse", 0); // pos = 384000 + t; the verse ends at 768000
    rig.run(50_048);
    assert_eq!(rig.cmd(jump("outro", JumpAt::SectionEnd)), Ok(vec![TransportEvent::Changed]));
    let queue = rig.info().queue;
    assert_eq!(queue.len(), 1);
    assert!(
        matches!(&queue[0], QueueEntry::Jump { section_id, at_sample: 768_000, .. } if section_id == "outro"),
        "{queue:?}"
    );
    rig.run(390_000);
    let line = 384_000; // engine time of the verse's end
    assert_eq!(rig.audio_at(line - 1), vec![(SongKey(0), 767_999, 1.0)], "plays on to the end sample");
    let audio = rig.audio_at(line);
    assert_eq!(audio.len(), 2, "old and new side during the crossfade: {audio:?}");
    assert!(audio.iter().any(|a| a.1 == 768_000), "the old side keeps going: {audio:?}");
    assert!(audio.iter().any(|a| a.1 == 1_536_000 && a.2 == 0.0), "the outro starts: {audio:?}");
    assert_eq!(rig.audio_at(line + 240), vec![(SongKey(0), 1_536_240, 1.0)], "5 ms = 240 samples");
    assert_eq!(rig.info().section_id.as_deref(), Some("outro"));
    assert!(rig.info().queue.is_empty(), "it happened");
}

#[test]
fn a_section_end_jump_during_a_repeat_lands_at_the_pass_end_and_ends_the_repeat() {
    let mut rig = grid_playing_from("tag", 0); // tag 1152000..1200100, 48100 long and off the grid
    rig.run(1280);
    rig.cmd(repeat(RepeatMode::Keep)).unwrap();
    assert_eq!(
        rig.info().repeat,
        Some(RepeatInfo { section_id: "tag".into(), mode: RepeatMode::Keep, passes: 1 })
    );
    rig.run(48_000); // the first pass ends at engine 48100: it repeats
    assert_eq!(rig.info().repeat.map(|r| r.passes), Some(2));
    rig.run(10_000);
    rig.cmd(jump("verse", JumpAt::SectionEnd)).unwrap();
    assert_eq!(rig.info().repeat, None, "the jump ends the repeat");
    rig.run(50_000);
    let line = 96_200; // the second pass ends there
    assert_eq!(rig.audio_at(line - 1), vec![(SongKey(0), 1_200_099, 1.0)]);
    assert_eq!(rig.audio_at(line + 240), vec![(SongKey(0), 384_240, 1.0)], "it jumps at the pass end");
    rig.run(60_000);
    assert_eq!(rig.info().repeat, None, "no third pass");
    let tag_starts = rig.marker_times(TransportEvent::SectionStart { song: SongKey(0), index: 3 });
    assert_eq!(tag_starts, vec![0, 48_100], "the tag started twice and no more");
}

#[test]
fn a_jump_at_section_end_outside_any_section_lands_on_the_next_section_start() {
    use SectionKind::*;
    let gappy = song(
        "gappy",
        0,
        &[(0, 120.0, 4, 4)],
        960_000,
        &[("one", Verse, 0, 96_000), ("two", Chorus, 200_000, 480_000), ("three", Outro, 480_000, 960_000)],
    );
    let mut rig = Rig::new(catalog(vec![gappy], vec![]));
    rig.cmd(cue("gappy", Some("one"))).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(100_096); // position 100096: no section holds it
    assert_eq!(rig.info().section_id, None);
    rig.cmd(jump("three", JumpAt::SectionEnd)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Jump { section_id: "three".into(), at_sample: 200_000 }));
    rig.run(120_000);
    assert_eq!(rig.audio_at(199_999), vec![(SongKey(0), 199_999, 1.0)], "the bar line at 192000 is no section");
    assert_eq!(rig.audio_at(200_240), vec![(SongKey(0), 480_240, 1.0)], "the next section's start");
}

#[test]
fn a_jump_at_section_end_in_the_last_section_lands_on_the_songs_end_sample() {
    let mut rig = grid_playing_from("outro", 0); // pos = 1536000 + t; the outro ends at the song's end
    rig.run(1280);
    rig.cmd(jump("verse", JumpAt::SectionEnd)).unwrap();
    assert_eq!(rig.info().pending, Some(Pending::Jump { section_id: "verse".into(), at_sample: 3_840_000 }));
    rig.run_to(2_308_096);
    assert_eq!(rig.audio_at(2_303_999), vec![(SongKey(0), 3_839_999, 1.0)], "plays on to the song's end");
    // Our reading: a jump there splices on the song's own last sample (a jump acts before the song's end does), so
    // the outro is heard to its end and the verse starts there.
    assert_eq!(rig.audio_at(2_304_240), vec![(SongKey(0), 384_240, 1.0)], "the verse from its start");
    assert_eq!(rig.info().state, TransportState::Playing);
    assert_eq!(rig.info().section_id.as_deref(), Some("verse"));
}

#[test]
fn repeat_once_plays_the_section_twice_from_its_start_then_goes_on() {
    let mut rig = grid_playing_from("chorus", 0); // chorus 768000..1152000
    rig.run(1280);
    rig.cmd(repeat(RepeatMode::Once)).unwrap();
    assert_eq!(
        rig.info().repeat,
        Some(RepeatInfo { section_id: "chorus".into(), mode: RepeatMode::Once, passes: 1 })
    );
    rig.run(384_000); // the chorus ends at engine 384000: it plays once more
    assert_eq!(rig.audio_at(384_240), vec![(SongKey(0), 768_240, 1.0)], "back to its start");
    assert_eq!(rig.info().repeat.map(|r| r.passes), Some(2));
    assert_eq!(rig.info().state, TransportState::Looping);
    rig.run(384_000); // the second pass ends at engine 768000: it goes on into the tag
    assert_eq!(rig.audio_at(768_000), vec![(SongKey(0), 1_152_000, 1.0)], "plays on at the section end");
    assert_eq!(rig.audio_at(768_001), vec![(SongKey(0), 1_152_001, 1.0)]);
    assert_eq!(rig.info().repeat, None);
    assert_eq!(rig.info().state, TransportState::Playing);
    let chorus_starts = rig.marker_times(TransportEvent::SectionStart { song: SongKey(0), index: 2 });
    assert_eq!(chorus_starts, vec![0, 384_000], "exactly two passes");
}

#[test]
fn repeat_keep_then_off_plays_on_at_the_section_end() {
    let mut rig = grid_playing_from("verse", 0); // verse 384000..768000
    rig.run(1280);
    rig.cmd(repeat(RepeatMode::Keep)).unwrap();
    assert_eq!(rig.info().state, TransportState::Looping);
    assert_eq!(rig.info().repeat.map(|r| r.mode), Some(RepeatMode::Keep));
    rig.run(384_000); // the verse ends at engine 384000
    assert_eq!(rig.audio_at(384_240), vec![(SongKey(0), 384_240, 1.0)], "a second pass");
    rig.run(10_000);
    assert_eq!(rig.cmd(repeat(RepeatMode::Off)), Ok(vec![TransportEvent::Changed]));
    assert_eq!(rig.info().repeat, None);
    assert_eq!(rig.info().state, TransportState::Playing);
    rig.run(400_000);
    assert_eq!(rig.audio_at(768_000), vec![(SongKey(0), 768_000, 1.0)], "plays on at the section end");
    assert_eq!(rig.audio_at(768_240), vec![(SongKey(0), 768_240, 1.0)]);
}

#[test]
fn repeat_off_also_ends_a_loop_and_a_vamp() {
    // A loop on the tag, which is behind the playhead: it queued a jump back at the next bar.
    let mut rig = grid_playing_from("chorus", 0);
    rig.run(1280);
    rig.cmd(looping("tag", true)).unwrap();
    assert_eq!(rig.info().state, TransportState::Looping);
    rig.cmd(repeat(RepeatMode::Off)).unwrap();
    assert_eq!(rig.info().pending, None, "the jump back the loop queued");
    assert_eq!(rig.info().state, TransportState::Playing);
    rig.run(500_000);
    assert_eq!(rig.audio_at(480_000), vec![(SongKey(0), 1_248_000, 1.0)], "plays on through the bar line");
    let tag_starts = rig.marker_times(TransportEvent::SectionStart { song: SongKey(0), index: 3 });
    assert_eq!(tag_starts, vec![384_000], "the tag played once and never again");

    // A vamp: it lets its section end and goes on.
    let mut rig = grid_playing_from("verse", 0);
    rig.run(1280);
    rig.cmd(vamp(true)).unwrap();
    assert_eq!(rig.info().state, TransportState::Vamping);
    rig.run(384_000); // the verse repeats at engine 384000
    rig.run(10_000);
    rig.cmd(repeat(RepeatMode::Off)).unwrap();
    assert_eq!(rig.info().state, TransportState::Vamping, "a vamp is still shown until it ends");
    assert_eq!(rig.info().pending, Some(Pending::VampExit { section_id: "verse".into(), at_sample: 768_000 }));
    rig.run(400_000);
    assert_eq!(rig.audio_at(768_000), vec![(SongKey(0), 768_000, 1.0)], "the verse ends and play goes on");
    assert_eq!(rig.info().repeat, None);
    assert_eq!(rig.info().state, TransportState::Playing);
}

#[test]
fn a_new_jump_replaces_a_queued_stop_and_the_other_way_round_with_its_own_id_and_by() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(50_048);
    rig.cmd_by(jump("tag", JumpAt::Bar), "Ana (leader)").unwrap();
    let first = rig.info().queue;
    assert_eq!(first.len(), 1);
    assert_eq!(entry_by(&first[0]), Some("Ana (leader)"));
    rig.cmd_by(stop(StopWhen::Bar), "Ben (leader)").unwrap();
    let second = rig.info().queue;
    assert_eq!(second.len(), 1, "one jump or stop at a time");
    assert!(matches!(second[0], QueueEntry::Stop { .. }), "{second:?}");
    assert_eq!(entry_by(&second[0]), Some("Ben (leader)"), "each entry keeps its own");
    assert!(second[0].id() > first[0].id(), "a number that only grows");
    assert_eq!(rig.info().pending, Some(Pending::Stop { at_sample: 480_000 }));
    rig.cmd_by(jump("tag", JumpAt::Bar), "Ana (leader)").unwrap();
    let third = rig.info().queue;
    assert!(matches!(third[0], QueueEntry::Jump { .. }), "{third:?}");
    assert_eq!(entry_by(&third[0]), Some("Ana (leader)"));
    assert!(third[0].id() > second[0].id());
    assert_eq!(rig.info().by.as_deref(), Some("Ana (leader)"));
    rig.run(100_000);
    assert!(rig.marker_times(TransportEvent::Stopped).is_empty(), "the stop was replaced");
}

#[test]
fn cancel_drops_a_jump_a_stop_and_a_next_item() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(50_048);
    rig.cmd(jump("tag", JumpAt::Bar)).unwrap();
    rig.cmd(cancel(rig.info().queue[0].id())).unwrap();
    assert!(rig.info().queue.is_empty());
    assert_eq!(rig.info().pending, None);
    rig.run(100_000);
    assert_eq!(rig.audio_at(96_000), vec![(SongKey(0), 480_000, 1.0)], "no splice at the bar line");

    let mut rig = grid_playing_from("verse", 0);
    rig.run(50_048);
    rig.cmd(stop(StopWhen::Bar)).unwrap();
    rig.cmd(cancel(rig.info().queue[0].id())).unwrap();
    assert_eq!(rig.info().pending, None);
    rig.run(100_000);
    assert!(rig.marker_times(TransportEvent::Stopped).is_empty(), "no stop at the bar line");

    let mut rig = Rig::new(fixture_catalog());
    rig.cmd(select("2026-11-29", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(200_000);
    rig.cmd(select("2026-11-29", 1)).unwrap();
    let queued = rig.info().queue;
    assert!(matches!(queued[0], QueueEntry::NextItem { .. }), "{queued:?}");
    rig.cmd(cancel(queued[0].id())).unwrap();
    assert!(rig.info().queue.is_empty(), "the next item is gone");
    assert_eq!(rig.info().pending, None);
    assert_eq!(rig.info().index, Some(0), "the playing item stays");
}

#[test]
fn cancel_of_an_executed_or_unknown_id_is_not_found_and_changes_nothing() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(50_048);
    rig.cmd(jump("tag", JumpAt::Bar)).unwrap();
    let id = rig.info().queue[0].id();
    rig.run(60_000); // the bar line passes: the jump happened
    assert_eq!(rig.info().section_id.as_deref(), Some("tag"));
    let before = rig.info();
    assert_eq!(rig.cmd(cancel(id)), Err(ErrorCode::NotFound), "a late press never starts anything");
    assert_eq!(rig.cmd(cancel(id + 100)), Err(ErrorCode::NotFound), "an unknown id");
    let after = rig.info();
    assert_eq!((after.queue, after.pending, after.position), (before.queue, before.pending, before.position));
    assert_eq!((after.state, after.section_id), (before.state, before.section_id));
}

#[test]
fn cancel_of_a_fade_out_is_busy() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(10_240);
    rig.cmd(stop(StopWhen::Fade)).unwrap();
    let queued = rig.info().queue;
    assert!(matches!(queued[0], QueueEntry::FadeOut { .. }), "{queued:?}");
    let id = queued[0].id();
    assert_eq!(rig.cmd(cancel(id)), Err(ErrorCode::Busy));
    rig.run(12_800);
    assert_eq!(rig.info().queue.len(), 1, "the fade is still queued");
    rig.run(144_000);
    assert_eq!(rig.info().queue, vec![], "and then it happened");
    assert_eq!(rig.cmd(cancel(id)), Err(ErrorCode::NotFound));
}

#[test]
fn two_people_each_queue_entry_keeps_its_own_presser() {
    let mut rig = Rig::new(fixture_catalog());
    rig.cmd(select("2026-11-29", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(200_000);
    rig.cmd_by(jump("bridge", JumpAt::Bar), "Ana (leader)").unwrap();
    let ana_id = rig.info().queue[0].id();
    rig.cmd_by(select("2026-11-29", 1), "Ben (leader)").unwrap();
    let queue = rig.info().queue;
    assert_eq!(queue.len(), 2);
    assert_eq!(entry_by(&queue[0]), Some("Ana (leader)"));
    assert_eq!(entry_by(&queue[1]), Some("Ben (leader)"));
    let ben_id = queue[1].id();
    // Ana jumps again: her entry takes a new id, Ben's next item keeps its own.
    rig.cmd_by(jump("chorus-2", JumpAt::Bar), "Ana (leader)").unwrap();
    let queue = rig.info().queue;
    assert_eq!(queue.len(), 2);
    assert!(queue[0].id() > ana_id, "a new entry, a new id");
    assert_eq!((entry_by(&queue[0]), queue[1].id()), (Some("Ana (leader)"), ben_id));
    assert_eq!(entry_by(&queue[1]), Some("Ben (leader)"));
}

#[test]
fn bars_left_counts_down_to_zero_and_is_null_where_it_is_not_known() {
    let mut rig = grid_playing_from("verse", 0); // bar 96000, pos = 384000 + t
    rig.run(1280); // position 385280, bar 5
    rig.cmd(stop(StopWhen::SectionEnd)).unwrap(); // the verse ends at 768000, bar 9
    assert_eq!(bars_left(&rig.info().queue[0]), Some(4));
    rig.run(192_000); // position 577280, bar 7
    assert_eq!(bars_left(&rig.info().queue[0]), Some(2));
    rig.run(96_000); // position 673280, bar 8
    assert_eq!(bars_left(&rig.info().queue[0]), Some(1));
    rig.cmd(jump("verse", JumpAt::Beat)).unwrap(); // the next beat line is 696000, still bar 8
    assert_eq!(bars_left(&rig.info().queue[0]), Some(0), "0 in the last bar");
    // A fade out is a length, not a song position.
    rig.cmd(stop(StopWhen::Fade)).unwrap();
    assert_eq!(bars_left(&rig.info().queue[0]), None);

    // A pickup is outside the bar grid: the next item's bars are not known.
    let mut rig = Rig::new(fixture_catalog());
    rig.cmd(select("2026-11-29", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(120_000); // the 48000-sample pickup plays from 112000
    assert!(rig.info().position < 48_000);
    rig.cmd(select("2026-11-29", 1)).unwrap();
    assert!(matches!(rig.info().queue[0], QueueEntry::NextItem { .. }));
    assert_eq!(bars_left(&rig.info().queue[0]), None);
}

#[test]
fn a_catalog_swap_keeps_a_queue_entry_or_drops_it_when_its_section_is_gone() {
    let mut rig = grid_playing_from("verse", 0);
    rig.run(50_048);
    rig.cmd_by(jump("tag", JumpAt::Bar), "Ana (leader)").unwrap();
    let id = rig.info().queue[0].id();
    rig.m.set_catalog(catalog(vec![grid_song("other"), grid_song("grid")], vec![]));
    let queue = rig.info().queue;
    assert_eq!(queue.len(), 1, "the same song, found again by id");
    assert_eq!(queue[0].id(), id, "the entry keeps its id");
    assert_eq!(entry_by(&queue[0]), Some("Ana (leader)"));
    assert!(matches!(&queue[0], QueueEntry::Jump { section_id, at_sample: 480_000, .. } if section_id == "tag"));
    // The song comes back without its sections: the jump goes with its section.
    let mut plain = grid_song("grid");
    plain.sections.clear();
    rig.m.set_catalog(catalog(vec![plain], vec![]));
    assert!(rig.info().queue.is_empty());
    assert_eq!(rig.info().pending, None);
    rig.run(60_000);
    assert_eq!(rig.audio_at(rig.t - 1)[0].0, SongKey(0), "the song plays on");
}

/// A second machine fed the same commands at the same times (the control thread's mirror, wl-audio).
#[test]
fn a_mirror_fed_the_same_commands_reports_the_same_queue() {
    let mut audio = grid_playing_from("verse", 0);
    let mut mirror = grid_playing_from("verse", 0);
    let step = |audio: &mut Rig, mirror: &mut Rig, cmd: TransportCmd| {
        audio.run(1_280);
        mirror.run(1_280);
        assert_eq!(audio.cmd(cmd.clone()), mirror.cmd(cmd));
        assert_eq!(audio.info().queue, mirror.info().queue, "different queue ids");
        assert_eq!(audio.info().repeat, mirror.info().repeat);
    };
    step(&mut audio, &mut mirror, jump("tag", JumpAt::Bar));
    step(&mut audio, &mut mirror, stop(StopWhen::SectionEnd));
    step(&mut audio, &mut mirror, jump("chorus", JumpAt::SectionEnd));
    step(&mut audio, &mut mirror, repeat(RepeatMode::Once));
    let id = audio.info().queue[0].id();
    step(&mut audio, &mut mirror, cancel(id));
    step(&mut audio, &mut mirror, repeat(RepeatMode::Keep));
    step(&mut audio, &mut mirror, stop(StopWhen::Fade));
    assert_eq!(audio.info().queue, mirror.info().queue);
}

// ---- transitions (CORE-API 11, 2026-11-30 player phase 3) ----

/// A 30 s song at 120 bpm 4/4 from 0: its bar lines are 0, 96000, 192000 and so on (bar 96000 samples long).
fn long_song(song_id: &str) -> Song {
    song(song_id, 0, &[(0, 120.0, 4, 4)], 1_440_000, &[("all", SectionKind::Verse, 0, 1_440_000)])
}

/// a crossfading into b: both 30 s, and a 5 s (240000 sample) crossfade starts on the bar line at or before
/// 1440000 - 240000, which is 1152000.
fn crossfading(kind: Transition, ms: u32) -> Rig {
    let list =
        setlist("set", vec![item_full("a", kind, Some(ms), None), item_full("b", Transition::Stop, None, None)]);
    let mut rig = Rig::new(long_pair(&list));
    playing(&mut rig);
    rig
}

/// The two 30 s songs behind this list, each row as given.
fn long_pair(list: &Setlist) -> Arc<Catalog> {
    catalog(vec![long_song("a"), long_song("b"), long_song("c")], vec![list.clone()])
}

/// a (30 s) hands over to b (3 s) with `kind` over `ms`, and b hands over to c (30 s) the same way: the incoming
/// item of the first transition ends long before the transition does.
fn short_incoming(kind: Transition, ms: u32) -> Arc<Catalog> {
    let b = song("b", 0, &[(0, 120.0, 4, 4)], 144_000, &[("all", SectionKind::Verse, 0, 144_000)]);
    let rows = vec![
        item_full("a", kind, Some(ms), None),
        item_full("b", Transition::Crossfade, Some(5000), None),
        item_full("c", Transition::Stop, None, None),
    ];
    catalog(vec![long_song("a"), b, long_song("c")], vec![setlist("set", rows)])
}

/// The outgoing song's gain where a crossfade of `ms` from `t0` puts it (equal power out).
fn crossfade_out(t: u64, t0: u64, ms: u32) -> f32 {
    let p = ((t - t0) as f64 / (ms as u64 * 48).max(1) as f64).min(1.0);
    (p * std::f64::consts::FRAC_PI_2).cos() as f32
}

/// The incoming song's gain where that crossfade puts it (equal power in).
fn crossfade_in(t: u64, t0: u64, ms: u32) -> f32 {
    let p = ((t - t0) as f64 / (ms as u64 * 48).max(1) as f64).min(1.0);
    (p * std::f64::consts::FRAC_PI_2).sin() as f32
}

#[test]
fn a_crossfade_starts_on_the_bar_line_at_or_before_the_end_minus_transition_ms() {
    let mut rig = crossfading(Transition::Crossfade, 5000);
    rig.run(1_160_000);
    assert_eq!(rig.audio_at(1_151_999), vec![(SongKey(0), 1_151_999, 1.0)], "one song before the bar line");
    let at = rig.audio_at(1_152_000);
    assert_eq!(at.len(), 2, "{at:?}");
    assert!(at.iter().any(|a| a.0 == SongKey(0) && (a.2 - 1.0).abs() < 1e-3), "the outgoing at full level: {at:?}");
    assert!(at.iter().any(|a| a.0 == SongKey(1) && a.1 == 0 && a.2 < 1e-3), "the incoming from its top: {at:?}");
    let info = rig.info();
    assert_eq!((info.song_id.as_deref(), info.position), (Some("b"), rig.t - 1_152_000), "the incoming is playing");
    let tr = info.transition.clone().expect("a transition runs");
    assert_eq!((tr.kind, tr.from_song_id.as_str()), (Transition::Crossfade, "a"));
    let left = ((1_392_000 - rig.t) * 1000 / 48_000) as u32;
    assert!(tr.ms_left.abs_diff(left) <= 1, "about 4 s of the 5 s crossfade left: {tr:?}");
    // Five seconds after it began the outgoing song is gone and the incoming one has played from its start.
    rig.run(240_000);
    assert_eq!(rig.audio_at(1_392_000), vec![(SongKey(1), 240_000, 1.0)]);
    assert!(rig.gain_of(1_391_999, SongKey(0)) < 1e-3, "the outgoing fades out by the end of the crossfade");
    assert_eq!(rig.info().transition, None);
    no_dropped_runs(&rig);
}

#[test]
fn the_two_songs_of_a_crossfade_keep_one_constant_power_all_the_way() {
    let mut rig = crossfading(Transition::Crossfade, 5000);
    rig.run(1_400_000);
    for dt in (0..240_000).step_by(997) {
        let audio = rig.audio_at(1_152_000 + dt);
        let power = gain_sum_sq(&audio);
        assert!((power - 1.0).abs() < 1e-3, "{dt}: {power} from {audio:?}");
        assert_eq!(audio.len(), 2, "{dt}: both songs play");
    }
    no_dropped_runs(&rig);
}

#[test]
fn the_outgoing_click_is_silent_after_50_ms_and_two_clicks_never_play() {
    let mut rig = crossfading(Transition::Crossfade, 5000);
    rig.run(1_200_000);
    assert!((rig.click_of(1_151_999, SongKey(0)) - 1.0).abs() < 1e-3, "the outgoing click plays before it starts");
    // 50 ms = 2400 samples.
    // A ramp is sampled at block ends, so the last one before 50 ms is a block long.
    for t in (1_154_400 + BLOCK as u64..1_200_000).step_by(533) {
        assert!(rig.click_of(t, SongKey(0)).abs() < 1e-3, "{t}: the outgoing click is silent");
        assert!(rig.click_of(t, SongKey(1)) > 0.99, "{t}: the incoming click plays at full level");
    }
    no_dropped_runs(&rig);
}

#[test]
fn an_overlap_plays_both_songs_at_full_level_to_the_outgoing_items_end() {
    let mut rig = crossfading(Transition::Overlap, 5000);
    rig.run(1_430_000);
    let tr = rig.info().transition.clone().expect("the transition runs to the item's end");
    assert!(tr.ms_left.abs_diff(208) <= 1, "10 s left of the overlap: {tr:?}");
    rig.run(20_000);
    // The 5 ms splice aside, both play at full level from the transition's bar line to the item's end.
    assert_eq!(rig.audio_at(1_152_240), vec![(SongKey(0), 1_152_240, 1.0), (SongKey(1), 240, 1.0)]);
    assert_eq!(rig.audio_at(1_439_999), vec![(SongKey(0), 1_439_999, 1.0), (SongKey(1), 287_999, 1.0)]);
    rig.run(2_000);
    assert!(rig.gain_of(1_440_240, SongKey(0)).abs() < 1e-3, "the outgoing ramps out over 5 ms");
    assert_eq!(rig.audio_at(1_440_240), vec![(SongKey(1), 288_240, 1.0)]);
    assert_eq!(rig.info().transition, None);
    no_dropped_runs(&rig);
}

#[test]
fn an_incoming_item_that_ends_under_a_transition_never_cuts_the_outgoing_song() {
    // a crossfades into a 3 s b; at b's end the outgoing song still plays at 0.95 of its level. It finishes its own
    // shape (the crossfade keeps falling to the transition's end) while the third item starts as auto_next, because
    // a transition may start only when no outgoing song is left (CORE-API 11, 2026-12-01).
    let mut rig = Rig::new(short_incoming(Transition::Crossfade, 15_000));
    playing(&mut rig);
    rig.run(820_000);
    let b_started = TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) };
    let c_started = TransportEvent::SongStart { song: SongKey(2), setlist_index: Some(2) };
    assert_eq!(rig.marker_times(b_started), vec![672_000], "the crossfade starts on the bar line at 672000");
    assert_eq!(rig.marker_times(c_started), vec![816_000], "c starts where b ends");
    for at in [816_064u64, 818_000, 820_000] {
        let want = crossfade_out(at, 672_000, 15_000);
        let got = rig.gain_of(at, SongKey(0));
        assert!((got - want).abs() < 1e-3, "{at}: the outgoing keeps falling on its own curve: {got} vs {want}");
    }
    rig.run(600_000);
    assert!(rig.gain_of(1_392_240, SongKey(0)).abs() < 1e-3, "its crossfade ends at 1392000");
    assert!(rig.audio_at(1_392_240).iter().any(|x| x.0 == SongKey(2)), "c plays on");
    no_dropped_runs(&rig);
    // An overlap plays the outgoing song at full level to ITS item's end, also when the incoming item ends first.
    let mut rig = Rig::new(short_incoming(Transition::Overlap, 5000));
    playing(&mut rig);
    rig.run(1_300_000);
    for at in [1_296_064u64, 1_300_000] {
        let got = rig.gain_of(at, SongKey(0));
        assert!((got - 1.0).abs() < 1e-6, "{at}: the outgoing is still at full level: {got}");
    }
    rig.run(200_000);
    assert!(rig.gain_of(1_440_240, SongKey(0)).abs() < 1e-3, "it ramps out over 5 ms at its item's end");
    no_dropped_runs(&rig);
}

#[test]
fn end_section_ends_the_item_where_that_section_ends() {
    let sections = [("one", SectionKind::Verse, 0, 384_000), ("two", SectionKind::Chorus, 384_000, 1_440_000)];
    let a = song("a", 0, &[(0, 120.0, 4, 4)], 1_440_000, &sections);
    let build = |transition| {
        let rows = vec![item_full("a", transition, None, Some("one")), item_full("b", Transition::Stop, None, None)];
        playing_rig(catalog(vec![a.clone(), long_song("b")], vec![setlist("set", rows)]))
    };
    let mut rig = build(Transition::Stop);
    rig.run(400_000);
    assert_eq!(rig.audio_at(383_999), vec![(SongKey(0), 383_999, 1.0)]);
    assert_eq!(rig.audio_at(384_240), vec![], "the item ends with its end_section");
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![384_000]);
    let info = rig.info();
    assert_eq!((info.state, info.index), (TransportState::Stopped, Some(1)));
    // The audio goes on in the file: whatever follows, the tracks ramp out over 5 ms there, never in one sample.
    let arranged_a = || {
        let song = arranged(a.clone(), "x", vec![blk("one1", "one")]);
        catalog(vec![song, long_song("b")], vec![setlist("set", vec![arranged_item("a", "x", 0)])])
    };
    let rigs = [Transition::Stop, Transition::AutoNext, Transition::ClickOn].map(build);
    for mut rig in rigs.into_iter().chain([playing_rig(arranged_a())]) {
        rig.run(400_000);
        for at in 383_900..384_400 {
            let group = (rig.gain_of(at, SongKey(0)) - rig.gain_of(at + 1, SongKey(0))).abs();
            let click = (rig.click_of(at, SongKey(0)) - rig.click_of(at + 1, SongKey(0))).abs();
            assert!(group < 0.01 && click < 0.01, "{at}: a step of {group}, its click {click}");
        }
        assert_eq!(rig.gain_of(383_999, SongKey(0)), 1.0, "full level to the item's end");
        assert_eq!(rig.gain_of(384_240, SongKey(0)), 0.0, "silent 5 ms later");
        assert!(rig.runs().iter().all(|(t, r)| r.song != SongKey(0) || t + r.len as u64 <= 384_240), "nothing after it");
    }
}

#[test]
fn a_last_item_stops_instead_of_transitioning() {
    let list = setlist("set", vec![item_full("a", Transition::Crossfade, Some(5000), None)]);
    let mut rig = Rig::new(long_pair(&list));
    playing(&mut rig);
    rig.run(1_500_000);
    assert_eq!(rig.info().transition, None, "a last item never fades into anything");
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![1_440_000]);
    assert_eq!(rig.audio_at(1_439_999), vec![(SongKey(0), 1_439_999, 1.0)]);
}

#[test]
fn a_next_song_the_catalog_does_not_have_stops_instead_of_transitioning() {
    let list = setlist(
        "set",
        vec![item_full("a", Transition::Crossfade, Some(5000), None), item_full("gone", Transition::Stop, None, None)],
    );
    let mut rig = Rig::new(catalog(vec![long_song("a")], vec![list]));
    playing(&mut rig);
    rig.run(1_500_000);
    assert_eq!(rig.info().transition, None);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![1_440_000]);
    assert_eq!(song_starts(&rig), 1, "only a started");
}

#[test]
fn a_transition_longer_than_the_song_starts_at_its_first_bar() {
    let a = song("a", 0, &[(0, 120.0, 4, 4)], 5_000, &[("all", SectionKind::Verse, 0, 5_000)]);
    let list = setlist(
        "set",
        vec![item_full("a", Transition::Crossfade, Some(15_000), None), item_full("b", Transition::Stop, None, None)],
    );
    let mut rig = Rig::new(catalog(vec![a, long_song("b")], vec![list]));
    playing(&mut rig);
    rig.run(2_000);
    // Never before the first bar and never in the past: the two songs start together.
    let audio = rig.audio_at(200);
    assert!(audio.iter().any(|x| x.0 == SongKey(0)), "{audio:?}");
    assert!(audio.iter().any(|x| x.0 == SongKey(1) && x.1 == 200 - 128), "{audio:?}");
    let starts = rig.marker_times(TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) });
    assert_eq!(starts.len(), 1, "one start for the incoming song");
    // The outgoing song's own end cuts nothing short: the incoming one goes on rising over its whole transition.
    rig.run(6_000);
    let step = largest_step(&rig, 1, rig.t - 2);
    assert!(step < 0.02, "no step where the old song ends: {step}");
    no_dropped_runs(&rig);
}

#[test]
fn a_transition_ms_outside_500_to_15000_is_refused() {
    for ms in [100u32, 20_000] {
        let list = setlist(
            "set",
            vec![item_full("a", Transition::Crossfade, Some(ms), None), item_full("b", Transition::Stop, None, None)],
        );
        let mut rig = Rig::new(long_pair(&list));
        rig.cmd(select("set", 0)).unwrap();
        assert_eq!(rig.cmd(play()), Err(ErrorCode::OutOfRange), "{ms} ms");
    }
}

#[test]
fn jump_repeat_and_seek_during_a_transition_move_only_the_incoming_song() {
    let mut rig = crossfading(Transition::Crossfade, 5000);
    rig.run(1_160_000);
    let t = rig.t;
    rig.cmd(jump("all", JumpAt::Now)).unwrap();
    rig.run(1_000);
    let audio = rig.audio_at(t + 240);
    assert!(audio.iter().any(|a| a.0 == SongKey(0) && a.1 == t + 240), "the outgoing goes on: {audio:?}");
    assert!(audio.iter().any(|a| a.0 == SongKey(1) && a.1 == 240), "the incoming spliced to its top: {audio:?}");
    let step = largest_step(&rig, t, rig.t - t - 2);
    assert!(step < 0.01, "the splice under the crossfade never steps: {step}");
    // A seek moves only the incoming song.
    rig.run(500);
    let before = rig.t;
    rig.cmd(seek(1_000_000)).unwrap();
    rig.run(500);
    let audio = rig.audio_at(rig.t - 1);
    assert!(audio.iter().any(|a| a.0 == SongKey(1) && a.1 == 1_000_000 + (rig.t - 1 - before)), "{audio:?}");
    assert!(audio.iter().any(|a| a.0 == SongKey(0) && a.1 == rig.t - 1), "the outgoing is untouched: {audio:?}");
    // A repeat runs on the incoming song only.
    rig.cmd(TransportCmd::Repeat(TransportRepeat { mode: RepeatMode::Keep, section_id: None })).unwrap();
    let info = rig.info();
    assert_eq!(info.state, TransportState::Looping);
    assert!(info.repeat.is_some(), "the incoming song repeats");
    assert_eq!(info.transition.map(|t| t.kind), Some(Transition::Crossfade), "the transition runs on");
}

#[test]
fn stop_now_ends_both_songs_of_a_transition_in_50_ms_with_one_stopped() {
    let mut rig = crossfading(Transition::Crossfade, 5000);
    rig.run(1_160_000);
    let t = rig.t;
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.run(3_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped).len(), 1, "one Stopped for two songs");
    // The 50 ms ramp starts where both songs play at, the incoming one's own share included: no jump.
    for song in [SongKey(0), SongKey(1)] {
        let (before, after) = (rig.gain_of(t - 1, song), rig.gain_of(t, song));
        assert!((after - before).abs() < 0.01, "{song:?}: {before} -> {after}");
    }
    assert_eq!(rig.audio_at(t + 2_400), vec![], "both songs silent 50 ms later");
    assert_eq!(rig.info().transition, None);
    assert_eq!(rig.info().state, TransportState::Stopped);
}

#[test]
fn fade_then_unfade_during_a_transition_returns_both_gains_without_a_step() {
    // A 15 s (720000 sample) crossfade from 672000 leaves room for a 3 s fade and its unfade inside it.
    let mut rig = crossfading(Transition::Crossfade, 15_000);
    rig.run(700_096);
    assert!(rig.info().transition.is_some(), "the crossfade runs from 672000");
    let t0 = 672_000;
    let t = rig.t;
    rig.cmd(fade(Some(3000))).unwrap();
    rig.run(20_000);
    assert!(rig.gain_of(rig.t - 1, SongKey(0)) < rig.gain_of(t, SongKey(0)), "the outgoing fades too");
    assert!(
        rig.gain_of(rig.t - 1, SongKey(1)) < crossfade_in(rig.t - 1, t0, 15_000),
        "and so does the incoming one, under its rising curve"
    );
    rig.cmd(TransportCmd::Unfade).unwrap();
    rig.run(40_000);
    // Both are back on their curves: the outgoing falls, the incoming rises, equal power.
    for at in [rig.t - 1_000, rig.t - 1] {
        let out = crossfade_out(at, t0, 15_000);
        let inside = crossfade_in(at, t0, 15_000);
        assert!((rig.gain_of(at, SongKey(0)) - out).abs() < 2e-2, "{at}: {} vs {out}", rig.gain_of(at, SongKey(0)));
        let got = rig.gain_of(at, SongKey(1));
        assert!((got - inside).abs() < 2e-2, "{at}: {got} vs {inside}");
    }
    let step = largest_step(&rig, t, rig.t - t - 2);
    assert!(step < 0.01, "no step in the gain: {step}");
    no_dropped_runs(&rig);
}

fn go_next(ms: Option<u32>) -> TransportCmd {
    TransportCmd::GoNext(TransportGoNext { fade_ms: ms })
}

/// a's own row waits for play; a press crossfades to b.
fn two_waiting_rows() -> Arc<Catalog> {
    let rows = vec![item_full("a", Transition::Stop, None, None), item_full("b", Transition::Stop, None, None)];
    let list = setlist("set", rows);
    long_pair(&list)
}

#[test]
fn go_next_starts_the_next_item_at_the_next_bar_line() {
    let mut rig = Rig::new(two_waiting_rows());
    playing(&mut rig);
    rig.run(10_000);
    rig.cmd(go_next(Some(2000))).unwrap();
    let queue = rig.info().queue;
    assert_eq!(queue.len(), 1, "{queue:?}");
    let entry = &queue[0];
    assert_eq!(bars_left(entry), Some(1), "{queue:?}");
    let matches_next = matches!(entry, QueueEntry::GoNext { item_id, song_id, .. }
        if item_id == "i2" && song_id == "b");
    assert!(matches_next, "{queue:?}");
    rig.run(190_000);
    // 2 s from the bar line the crossfade is done and only the next item plays.
    let audio = rig.audio_at(96_240);
    assert!(audio.iter().any(|x| x.0 == SongKey(1) && x.1 == 240), "the next item starts there: {audio:?}");
    assert!(audio.iter().any(|x| x.0 == SongKey(0)), "the old song fades: {audio:?}");
    assert_eq!(rig.audio_at(192_000), vec![(SongKey(1), 96_000, 1.0)]);
    assert_eq!(rig.info().song_id.as_deref(), Some("b"));
    no_dropped_runs(&rig);
}

#[test]
fn go_next_waits_for_the_next_items_first_second_and_is_tried_at_the_next_bar() {
    // The page pool refuses the next item's first second: the press never starts a silent song; the entry stays
    // queued and is tried at the next bar line (CORE-API 11, 2026-12-01).
    let mut rig = Rig::new(two_waiting_rows());
    playing(&mut rig);
    rig.run(10_000);
    rig.hold = true;
    rig.cmd(go_next(Some(2000))).unwrap();
    rig.run_to(96_128);
    let starts = TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) };
    assert!(rig.marker_times(starts).is_empty(), "the next item never starts unloaded");
    assert_eq!(rig.audio_at(96_000), vec![(SongKey(0), 96_000, 1.0)], "a plays on alone");
    assert_eq!(rig.info().transition, None, "no transition starts");
    let queue = rig.info().queue;
    assert_eq!(queue.len(), 1, "the press stayed queued: {queue:?}");
    assert_eq!(bars_left(&queue[0]), Some(1), "tried at the next bar line: {queue:?}");
    // The pages arrive: the press starts on the next bar line instead.
    rig.hold = false;
    rig.run(100_000);
    assert_eq!(rig.marker_times(starts), vec![192_000]);
    let audio = rig.audio_at(192_240);
    assert!(audio.iter().any(|x| x.0 == SongKey(1) && x.1 == 240), "b starts there: {audio:?}");
    assert!(rig.info().queue.is_empty());
    no_dropped_runs(&rig);
}

#[test]
fn go_next_out_of_an_arrangement_lands_on_the_next_bar_of_arrangement_time() {
    // a1 a2 b1: the arrangement plays a twice, so arrangement 192000 is the song's own 96000. The pool refuses the
    // press on its first line, 96000: it stays queued and is tried on the next bar of the arrangement, 192000, where
    // the next item starts at its first BLOCK (b, 96000) as an arrangement plays (CORE-API 11, 2026-12-01).
    let mut first = item_full("arr", Transition::Crossfade, Some(2000), None);
    first.arrangement_id = Some("aab".into());
    let blocks = vec![blk("a1", "a"), blk("a2", "a"), blk("b1", "b")];
    let other = arranged(arr_song("other"), "bc", vec![blk("b1", "b"), blk("c1", "c")]);
    let rows = vec![first, arranged_item("other", "bc", 0)];
    let song = arranged(arr_song("arr"), "aab", blocks);
    let mut rig = Rig::new(catalog(vec![song, other], vec![setlist("set", rows)]));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(10_000);
    rig.hold = true;
    rig.cmd(go_next(Some(2000))).unwrap();
    rig.run_to(96_128);
    let starts = TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) };
    assert!(rig.marker_times(starts).is_empty(), "the next item never starts unloaded");
    assert!(rig.audio_at(96_000).iter().all(|a| a.0 == SongKey(0)), "a plays on alone");
    assert_eq!(rig.info().transition, None, "no transition starts");
    assert_eq!(rig.info().queue.len(), 1, "the press stayed queued");
    // The pages arrive: the press starts on the next bar of arrangement time, 192000, where a2 ends and b1 follows.
    rig.hold = false;
    rig.run(100_000);
    assert_eq!(rig.marker_times(starts), vec![192_000]);
    let audio = rig.audio_at(192_000);
    assert!(audio.iter().any(|x| x.0 == SongKey(1) && x.1 == 96_000), "the next item's first block: {audio:?}");
    assert!(rig.info().queue.is_empty(), "the press happened");
    no_dropped_runs(&rig);
}

#[test]
fn go_next_can_be_cancelled_before_its_bar_line() {
    let mut rig = Rig::new(two_waiting_rows());
    playing(&mut rig);
    rig.run(10_000);
    rig.cmd(go_next(Some(2000))).unwrap();
    let id = rig.info().queue[0].id();
    rig.cmd(cancel(id)).unwrap();
    assert!(rig.info().queue.is_empty());
    rig.run(1_430_000);
    assert_eq!(song_starts(&rig), 1, "b never started");
    assert_eq!(rig.info().transition, None);
    assert_eq!(rig.audio_at(1_439_999), vec![(SongKey(0), 1_439_999, 1.0)]);
}

#[test]
fn a_go_next_in_the_block_where_a_transition_is_due_is_busy() {
    // The transition due in that block starts on that bar line: a press accepted there would be silently dropped
    // when it starts, so it answers `busy` (CORE-API 11, 2026-12-01).
    let mut rig = crossfading(Transition::Crossfade, 5000);
    rig.run_to(1_152_000);
    assert_eq!(rig.info().transition, None, "the decision for 1152000 has not been taken yet");
    assert_eq!(rig.cmd(go_next(None)), Err(ErrorCode::Busy));
}

#[test]
fn a_stop_queued_before_the_item_ends_stops_instead_of_transitioning() {
    // a's second section ends at 1200000, inside the crossfade that would start at 1152000 and hand over to b: the
    // stop is a person's decision and wins, so no transition starts (CORE-API 11, 2026-12-01).
    let sections = [("one", SectionKind::Verse, 0, 1_200_000), ("two", SectionKind::Chorus, 1_200_000, 1_440_000)];
    let a = song("a", 0, &[(0, 120.0, 4, 4)], 1_440_000, &sections);
    let rows =
        vec![item_full("a", Transition::Crossfade, Some(5000), None), item_full("b", Transition::Stop, None, None)];
    let mut rig = Rig::new(catalog(vec![a, long_song("b")], vec![setlist("set", rows)]));
    playing(&mut rig);
    rig.run(1_100_000);
    rig.cmd(stop(StopWhen::SectionEnd)).unwrap();
    rig.run(400_000);
    assert_eq!(rig.info().transition, None, "no transition starts");
    let b_started = TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) };
    assert!(rig.marker_times(b_started).is_empty(), "b never starts");
    assert_eq!(rig.audio_at(1_152_000), vec![(SongKey(0), 1_152_000, 1.0)], "a plays on alone");
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![1_202_400], "the 50 ms ramp from the section end");
    assert!(rig.info().queue.is_empty(), "the stop happened");
}

#[test]
fn go_next_is_busy_during_a_transition_and_not_found_without_a_next_item() {
    let mut rig = crossfading(Transition::Crossfade, 5000);
    rig.run(1_160_000);
    assert_eq!(rig.cmd(go_next(None)), Err(ErrorCode::Busy), "a transition already runs");
    let mut rig = Rig::new(two_waiting_rows());
    playing(&mut rig);
    rig.run(1_000);
    assert_eq!(rig.cmd(go_next(Some(100))), Err(ErrorCode::OutOfRange), "a length outside 500..15000");
    let alone = setlist("set", vec![item_full("a", Transition::Stop, None, None)]);
    let mut rig = Rig::new(long_pair(&alone));
    playing(&mut rig);
    rig.run(1_000);
    assert_eq!(rig.cmd(go_next(None)), Err(ErrorCode::NotFound), "nothing follows a");
    assert!(rig.info().queue.is_empty());
}

#[test]
fn a_catalog_save_mid_transition_keeps_both_songs_and_they_play_on_when_deleted() {
    let mut rig = crossfading(Transition::Crossfade, 5000);
    rig.run(1_160_000);
    let list = setlist(
        "set",
        vec![item_full("a", Transition::Crossfade, Some(5000), None), item_full("b", Transition::Stop, None, None)],
    );
    // The same list with the songs the other way round: b is key 0, a key 1.
    rig.m.set_catalog(catalog(vec![long_song("b"), long_song("a")], vec![list.clone()]));
    rig.run(1_000);
    let audio = rig.audio_at(rig.t - 1);
    assert!(audio.iter().any(|x| x.0 == SongKey(1) && x.1 == rig.t - 1), "the outgoing was remapped: {audio:?}");
    assert!(audio.iter().any(|x| x.0 == SongKey(0)), "the incoming was remapped: {audio:?}");
    // The outgoing song leaves the library: it plays on from the retired catalog.
    rig.m.set_catalog(catalog(vec![long_song("b")], vec![list.clone()]));
    rig.run(1_000);
    let audio = rig.audio_at(rig.t - 1);
    assert!(audio.iter().any(|x| x.0 == SongKey(1)), "the deleted outgoing song plays on: {audio:?}");
    let tr = rig.info().transition.clone().expect("the transition runs on");
    assert_eq!(tr.from_song_id, "a");
    // The incoming song leaves too: it plays on as well.
    rig.m.set_catalog(catalog(vec![], vec![list.clone()]));
    rig.run(1_000);
    assert_eq!(rig.info().song_id.as_deref(), Some("b"));
    let audio = rig.audio_at(rig.t - 1);
    assert!(audio.iter().any(|x| x.0 == SongKey(0)), "the deleted incoming song plays on: {audio:?}");
    no_dropped_runs(&rig);
}

#[test]
fn a_row_reorder_mid_transition_keeps_the_incoming_row_and_its_next() {
    let list = setlist(
        "set",
        vec![
            item_full("a", Transition::Crossfade, Some(5000), None),
            item_full("b", Transition::AutoNext, None, None),
            item_full("c", Transition::Stop, None, None),
        ],
    );
    let mut rig = Rig::new(long_pair(&list));
    playing(&mut rig);
    rig.run(1_160_000);
    assert!(rig.info().transition.is_some());
    // b moves above a: the incoming row is row 0 now and c the row after it.
    let moved: Vec<SetlistItem> = [1usize, 2, 0].iter().map(|&i| list.items[i].clone()).collect();
    let songs = vec![long_song("a"), long_song("b"), long_song("c")];
    rig.m.set_catalog(catalog(songs, vec![Setlist { items: moved, ..list.clone() }]));
    rig.run(1_000);
    let info = rig.info();
    assert_eq!(
        (info.index, info.item_id.as_deref(), info.song_id.as_deref()),
        (Some(0), Some("i2"), Some("b")),
        "the incoming row moved with its item"
    );
    assert_eq!(info.transition.as_ref().map(|t| t.from_song_id.clone()), Some("a".to_string()));
    // b ends 1440000 samples after it started: its own row's auto_next starts c, the row after it.
    rig.run(1_500_000);
    assert_eq!(song_starts(&rig), 3, "a, b and then c");
    let c_started = TransportEvent::SongStart { song: SongKey(2), setlist_index: Some(1) };
    assert_eq!(rig.marker_times(c_started), vec![1_152_000 + 1_440_000]);
}

#[test]
fn a_transition_starts_the_incoming_song_once() {
    let mut rig = crossfading(Transition::Crossfade, 5000);
    rig.run(2_700_000);
    assert_eq!(song_starts(&rig), 2, "the old song never starts again");
    let b_started = TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) };
    assert_eq!(rig.marker_times(b_started), vec![1_152_000]);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![1_152_000 + 1_440_000], "b plays to its own end");
}

#[test]
fn a_held_transition_plays_to_the_end_and_starts_the_next_item_after_it() {
    let mut rig = crossfading(Transition::Crossfade, 5000);
    rig.hold = true;
    rig.run(1_200_000);
    assert_eq!(rig.info().transition, None, "the transition was held");
    assert_eq!(rig.audio_at(1_151_999), vec![(SongKey(0), 1_151_999, 1.0)]);
    assert_eq!(rig.audio_at(1_152_000), vec![(SongKey(0), 1_152_000, 1.0)], "a plays on alone");
    rig.run(300_000);
    let starts = rig.marker_times(TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) });
    assert_eq!(starts, vec![1_440_000], "the next item starts at a's end");
    assert_eq!(rig.audio_at(1_440_000), vec![(SongKey(1), 0, 1.0)]);
    assert!(rig.marker_times(TransportEvent::Stopped).is_empty());
}

/// Two machines fed the same commands, blocks and transition decisions (the control thread's mirror, wl-audio): they
/// stay equal, the transition view and the queue included.
#[test]
fn a_mirror_fed_the_same_commands_and_transition_decisions_stays_equal() {
    let list = setlist(
        "set",
        vec![
            item_full("a", Transition::Crossfade, Some(500), None),
            item_full("b", Transition::Overlap, Some(800), None),
            item_full("c", Transition::Crossfade, None, None),
            item_full("a", Transition::Stop, None, None),
        ],
    );
    let build = || long_pair(&list);
    let mut audio = Rig::new(build());
    let mut mirror = Rig::new(build());
    let walk = |audio: &mut Rig, mirror: &mut Rig, cmd: TransportCmd| {
        audio.run(200_000);
        mirror.run(200_000);
        assert_eq!(audio.cmd(cmd.clone()), mirror.cmd(cmd));
        assert_eq!(audio.info(), mirror.info(), "the mirror sees the same transport");
    };
    walk(&mut audio, &mut mirror, select("set", 0));
    walk(&mut audio, &mut mirror, play());
    walk(&mut audio, &mut mirror, jump("all", JumpAt::Bar));
    walk(&mut audio, &mut mirror, seek(1_000_000));
    walk(&mut audio, &mut mirror, go_next(Some(700)));
    walk(&mut audio, &mut mirror, stop(StopWhen::SectionEnd));
    walk(&mut audio, &mut mirror, TransportCmd::Unfade);
    walk(&mut audio, &mut mirror, TransportCmd::Next);
    // The click on its own (CORE-API 11, 2026-11-30 player phase 3): stopped, a change, a start that waits for its
    // bar line, a stop queued for it and its end.
    walk(&mut audio, &mut mirror, stop(StopWhen::Now));
    walk(&mut audio, &mut mirror, click(true, Some(90.0), Some(3)));
    walk(&mut audio, &mut mirror, click(true, Some(132.0), None));
    walk(&mut audio, &mut mirror, select("set", 0));
    walk(&mut audio, &mut mirror, play());
    walk(&mut audio, &mut mirror, go_next(None));
    walk(&mut audio, &mut mirror, stop(StopWhen::Bar));
    walk(&mut audio, &mut mirror, click(true, None, None));
    walk(&mut audio, &mut mirror, click(false, None, None));
    walk(&mut audio, &mut mirror, click(false, None, None));
    // The blocks already took every due transition through both machines the same way.
    assert_eq!(audio.info(), mirror.info());
    assert_eq!(audio.marker_times(TransportEvent::Stopped), mirror.marker_times(TransportEvent::Stopped));
    assert_eq!(song_starts(&audio), song_starts(&mirror));
}

// ---- the click on its own (CORE-API 11, 2026-11-30 player phase 3) ----

/// `transport.click {on, bpm?, beats?}`.
fn click(on: bool, bpm: Option<f64>, beats: Option<u32>) -> TransportCmd {
    TransportCmd::Click(TransportClick { on, bpm, beats })
}

/// A one-section song from sample 0 at 120 bpm, `ts` beats to a bar, `length` long.
fn ts_song(song_id: &str, ts: u32, length: u64) -> Song {
    song(song_id, 0, &[(0, 120.0, ts, 4)], length, &[("all", SectionKind::Verse, 0, length)])
}

/// a ends by going on with its click; b (4 s) is the ready item, with `bars` count-in bars.
fn click_ended(a: Song, bars: u8) -> Rig {
    let rows = vec![item_full("a", Transition::ClickOn, None, None), item("b", bars, None, Transition::Stop)];
    let mut rig = Rig::new(catalog(vec![a, short_song("b")], vec![setlist("set", rows)]));
    playing(&mut rig);
    rig
}

#[test]
fn a_click_on_item_hands_the_click_on_after_the_last_bar_of_a_four_four_song() {
    // a is two bars of 4/4 (192000 = bar 3 beat 1): the stems end there and the click takes the grid over.
    let mut rig = click_ended(ts_song("a", 4, 192_000), 0);
    rig.run(200_000);
    assert_eq!(rig.audio_at(192_000), vec![], "the stems end");
    let info = rig.info();
    assert_eq!(info.state, TransportState::Click);
    assert_eq!(info.click, Some(ClickInfo { bpm: 120.0, beats: 4 }));
    assert_eq!((info.bar, info.beat), (3, 1), "the click carries on from the song's grid");
    rig.run(120_000);
    assert_eq!(
        rig.clicks(),
        vec![(192_000, true), (216_000, false), (240_000, false), (264_000, false), (288_000, true), (312_000, false)],
        "one click per beat of the old grid, the first beat of a bar accented"
    );
}

#[test]
fn the_click_goes_on_in_six_eight_after_a_six_eight_song() {
    // a is two bars of 6/8 (288000 = bar 3 beat 1): six beats to a bar from there.
    let mut rig = click_ended(ts_song("a", 6, 288_000), 0);
    rig.run(432_000 + 128);
    assert_eq!(rig.info().click, Some(ClickInfo { bpm: 120.0, beats: 6 }));
    assert_eq!(
        rig.clicks(),
        vec![
            (288_000, true),
            (312_000, false),
            (336_000, false),
            (360_000, false),
            (384_000, false),
            (408_000, false),
            (432_000, true),
        ]
    );
}

#[test]
fn a_song_that_ends_off_the_beat_puts_the_first_click_on_the_next_beat_line() {
    // a is 250000 long (bar 3 beat 3): the next beat line of the grid is 264000, bar 3 beat 4.
    let mut rig = click_ended(ts_song("a", 4, 250_000), 0);
    rig.run(300_000);
    assert_eq!(rig.clicks(), vec![(264_000, false), (288_000, true)]);
    let info = rig.info();
    assert_eq!(info.state, TransportState::Click);
    assert_eq!((info.bar, info.beat), (4, 1), "the counts go on: the beat at 288000 is bar 4 beat 1");
}

#[test]
fn a_tempo_and_bar_length_change_takes_effect_at_the_next_beat() {
    let mut rig = Rig::new(catalog(vec![], vec![]));
    rig.cmd(click(true, Some(90.0), Some(4))).unwrap();
    rig.run(10_000);
    // The next beat is still the old grid's (32000); from it the click runs at 120 bpm, 6 beats to a bar.
    rig.cmd(click(true, Some(120.0), Some(6))).unwrap();
    rig.run(160_000);
    let hits = rig.clicks();
    let at: Vec<u64> = hits.iter().map(|c| c.0).collect();
    assert_eq!(at, vec![0, 32_000, 56_000, 80_000, 104_000, 128_000, 152_000]);
    let accents: Vec<bool> = hits.iter().map(|c| c.1).collect();
    assert_eq!(accents, vec![true, false, false, false, false, false, true], "the accent moves to the new bar");
    assert_eq!(rig.info().click, Some(ClickInfo { bpm: 120.0, beats: 6 }));
}

#[test]
fn the_click_starts_only_when_nothing_plays() {
    let rows = vec![item("b", 1, None, Transition::Stop)];
    let mut rig = Rig::new(catalog(vec![short_song("b")], vec![setlist("set", rows)]));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    assert_eq!(rig.info().state, TransportState::CountIn);
    assert_eq!(rig.cmd(click(true, None, None)), Err(ErrorCode::Busy), "while the item's count-in runs");
    rig.run(60_000);
    assert_eq!(rig.cmd(click(true, None, None)), Err(ErrorCode::Busy), "while the song plays");
    rig.run(300_000);
    assert_eq!(rig.info().state, TransportState::Stopped, "b started at 96000 and ended at 288000");
    rig.cmd(click(true, None, None)).expect("only the click runs");
}

#[test]
fn a_click_tempo_or_bar_length_outside_its_range_is_out_of_range() {
    let mut rig = Rig::new(catalog(vec![], vec![]));
    for bpm in [19.0, 301.0, f64::NAN] {
        assert_eq!(rig.cmd(click(true, Some(bpm), None)), Err(ErrorCode::OutOfRange), "{bpm}");
    }
    for beats in [1, 13] {
        assert_eq!(rig.cmd(click(true, None, Some(beats))), Err(ErrorCode::OutOfRange), "{beats}");
    }
    assert_eq!(rig.info().state, TransportState::Stopped, "nothing started");
    rig.cmd(click(true, Some(300.0), Some(12))).unwrap();
    assert_eq!(rig.info().click, Some(ClickInfo { bpm: 300.0, beats: 12 }));
}

#[test]
fn stop_now_ends_the_click_at_once() {
    let mut rig = click_ended(ts_song("a", 4, 192_000), 0);
    rig.run(216_000);
    let before = rig.clicks().len();
    let t = rig.t;
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.run(200_000);
    assert_eq!(rig.info().state, TransportState::Stopped);
    assert_eq!(
        rig.marker_times(TransportEvent::Stopped),
        vec![192_000, t],
        "a's end and then the stop: a click has nothing to ramp"
    );
    assert_eq!(rig.clicks().len(), before, "no click after the stop");
    assert_eq!(rig.info().click, None);
}

#[test]
fn a_fade_stop_while_only_the_click_runs_ends_it_at_once() {
    let mut rig = click_ended(ts_song("a", 4, 192_000), 0);
    rig.run(216_000);
    let before = rig.clicks().len();
    let t = rig.t;
    rig.cmd(fade(None)).unwrap();
    rig.run(200_000);
    assert_eq!(rig.info().state, TransportState::Stopped, "nothing has a level to fade: the click stops with the stop");
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![192_000, t]);
    assert_eq!(rig.clicks().len(), before, "no click after the stop");
}

#[test]
fn stop_bar_and_section_end_end_the_click_at_its_next_bar_line() {
    for when in [StopWhen::Bar, StopWhen::SectionEnd] {
        let mut rig = click_ended(ts_song("a", 4, 192_000), 0);
        rig.run(200_000); // the click is in its bar 3 (192000..288000)
        rig.cmd(stop(when)).unwrap();
        assert_eq!(bars_left(&rig.info().queue[0]), Some(1), "{when:?}: the queue counts to the click's bar");
        rig.run(200_000);
        assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![192_000, 288_000], "{when:?}");
        assert_eq!(rig.info().state, TransportState::Stopped, "{when:?}");
        assert!(rig.clicks().iter().all(|c| c.0 < 288_000), "{when:?}: no click on the bar line it stops at");
    }
}

#[test]
fn play_while_the_click_runs_starts_the_count_in_at_the_next_bar_line() {
    let mut rig = click_ended(ts_song("a", 4, 192_000), 1);
    rig.run(200_000);
    rig.cmd(play()).unwrap();
    let info = rig.info();
    assert_eq!(info.state, TransportState::Click, "the click runs until the bar line");
    assert_eq!(info.queue.len(), 1, "{:?}", info.queue);
    let entry = &info.queue[0];
    let matches_next =
        matches!(entry, QueueEntry::NextItem { index: 1, item_id, song_id, .. } if item_id == "i2" && song_id == "b");
    assert!(matches_next, "{:?}", info.queue);
    assert_eq!(bars_left(entry), Some(1), "the start waits for the click's bar 4");
    rig.run(300_000);
    // The count-in replaces the click on the bar line, and b's first bar is 96000 later.
    assert_eq!(
        rig.clicks(),
        vec![
            (192_000, true),
            (216_000, false),
            (240_000, false),
            (264_000, false),
            (288_000, true),
            (312_000, false),
            (336_000, false),
            (360_000, false),
        ],
        "one click at the bar line, the count-in's, never two"
    );
    assert_eq!(rig.info().state, TransportState::Playing);
    assert_eq!(rig.audio_at(384_000), vec![(SongKey(1), 0, 1.0)]);
    assert_eq!(
        rig.marker_times(TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) }),
        vec![384_000]
    );
}

#[test]
fn play_while_the_click_runs_starts_the_song_at_the_next_bar_line_without_a_count_in() {
    let mut rig = click_ended(ts_song("a", 4, 192_000), 0);
    rig.run(200_000);
    rig.cmd(play()).unwrap();
    rig.run(200_000);
    assert_eq!(rig.clicks(), vec![(192_000, true), (216_000, false), (240_000, false), (264_000, false)]);
    assert_eq!(rig.audio_at(288_000), vec![(SongKey(1), 0, 1.0)], "the song starts on the click's bar line");
    assert_eq!(rig.info().state, TransportState::Playing);
}

#[test]
fn go_next_while_the_click_runs_starts_the_ready_item_at_the_next_bar_line() {
    let mut rig = click_ended(ts_song("a", 4, 192_000), 0);
    rig.run(200_000);
    rig.cmd(go_next(None)).unwrap();
    assert_eq!(rig.info().state, TransportState::Click);
    rig.run(200_000);
    assert_eq!(rig.audio_at(288_000), vec![(SongKey(1), 0, 1.0)], "nothing fades: the ready item simply starts");
    assert_eq!(rig.info().item_id.as_deref(), Some("i2"));
    assert_eq!(rig.info().state, TransportState::Playing);
}

#[test]
fn a_cancelled_start_leaves_the_click_running() {
    let mut rig = click_ended(ts_song("a", 4, 192_000), 1);
    rig.run(200_000);
    rig.cmd(play()).unwrap();
    let id = rig.info().queue[0].id();
    rig.cmd(TransportCmd::Cancel(TransportCancel { queue_id: id })).unwrap();
    assert!(rig.info().queue.is_empty(), "the waiting start is gone");
    rig.run(200_000);
    assert_eq!(
        rig.clicks(),
        vec![
            (192_000, true),
            (216_000, false),
            (240_000, false),
            (264_000, false),
            (288_000, true),
            (312_000, false),
            (336_000, false),
            (360_000, false),
            (384_000, true),
        ],
        "the click plays straight through the bar line the start waited for"
    );
    assert_eq!(rig.info().state, TransportState::Click);
    assert_eq!(song_starts(&rig), 1, "only a started");
}

#[test]
fn jump_loop_repeat_seek_vamp_and_unfade_while_the_click_runs_are_not_playing() {
    let mut rig = click_ended(ts_song("a", 4, 192_000), 0);
    rig.run(200_000);
    for cmd in [
        jump("all", JumpAt::Bar),
        looping("all", true),
        TransportCmd::Repeat(TransportRepeat { mode: RepeatMode::Keep, section_id: None }),
        seek(0),
        TransportCmd::Vamp(TransportVamp { on: true }),
        TransportCmd::Unfade,
    ] {
        assert_eq!(rig.cmd(cmd.clone()), Err(ErrorCode::NotPlaying), "{cmd:?}");
    }
    assert_eq!(rig.info().state, TransportState::Click);
}

#[test]
fn a_click_change_moves_the_start_that_waits_to_the_new_grids_bar_line() {
    // The click runs from the song's last bar line at 192000 (bar 3 beat 1) and a play waits for the bar line at
    // 288000. The click is then made slower, before that line: the bar lines move, and the start goes with them, to
    // the new grid's next one (216000 + three beats of 48000 = 360000; CORE-API 11, 2026-11-30 player phase 3). A
    // start left on the old grid's line would cut the click mid-bar and begin off the grid the desk sees.
    let mut rig = click_ended(ts_song("a", 4, 192_000), 0);
    rig.run(200_000);
    rig.cmd(play()).unwrap();
    rig.cmd(click(true, Some(60.0), None)).unwrap();
    let queue = rig.info().queue.clone();
    assert!(matches!(&queue[0], QueueEntry::NextItem { index: 1, .. }), "{queue:?}");
    assert_eq!(bars_left(&queue[0]), Some(1), "the start counts to the new grid's bar line: {queue:?}");
    rig.run(400_000);
    assert_eq!(
        rig.clicks(),
        vec![(192_000, true), (216_000, false), (264_000, false), (312_000, false)],
        "the click keeps the beat it re-anchored on and slows down from there"
    );
    assert!(rig.audio_at(288_000).is_empty(), "the old grid's bar line starts nothing");
    assert_eq!(rig.audio_at(360_000), vec![(SongKey(1), 0, 1.0)], "b starts on the new grid's bar line");
    assert_eq!(
        rig.marker_times(TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) }),
        vec![360_000]
    );
}

#[test]
fn a_catalog_save_during_the_click_keeps_its_grid_and_the_start_that_waits() {
    let mut rig = click_ended(ts_song("a", 4, 192_000), 1);
    rig.run(200_000);
    rig.cmd(play()).unwrap();
    let before = rig.info();
    // The library is saved again with the rows reordered: the click's grid is the machine's own, and the start that
    // waits for the bar line is still the item it was queued for.
    let rows = vec![item("b", 1, None, Transition::Stop), item_full("a", Transition::ClickOn, None, None)];
    let mut list = setlist("set", rows);
    list.items[0].id = "i2".into();
    list.items[1].id = "i1".into();
    rig.m.set_catalog(catalog(vec![ts_song("a", 4, 192_000), short_song("b")], vec![list]));
    let after = rig.info();
    assert_eq!(after.state, TransportState::Click);
    assert_eq!(after.click, before.click);
    assert_eq!((after.bar, after.beat), (before.bar, before.beat));
    rig.run(200_000);
    assert_eq!(rig.audio_at(384_000), vec![(SongKey(1), 0, 1.0)], "b starts on its count-in's end");
    assert_eq!(rig.info().item_id.as_deref(), Some("i2"));
}

// ---- arrangements (CORE-API 11, 2026-11-30 player phase 5) ----

/// A song of four one-bar sections at 120 bpm 4/4 from sample 0 (a bar is 96000 samples): a, b, c and d.
fn arr_song(song_id: &str) -> Song {
    song(
        song_id,
        0,
        &[(0, 120.0, 4, 4)],
        384_000,
        &[
            ("a", SectionKind::Verse, 0, 96_000),
            ("b", SectionKind::Chorus, 96_000, 192_000),
            ("c", SectionKind::Bridge, 192_000, 288_000),
            ("d", SectionKind::Outro, 288_000, 384_000),
        ],
    )
}

/// A block of an arrangement: a section, no trim, no early pickup.
fn blk(id: &str, section: &str) -> ArrangementBlock {
    ArrangementBlock { id: id.into(), section_id: section.into(), from_bar: None, to_bar: None, early_beats: 0 }
}

/// `song` with one arrangement `id` playing `blocks`.
fn arranged(mut song: Song, id: &str, blocks: Vec<ArrangementBlock>) -> Song {
    song.arrangements = vec![Arrangement { id: id.into(), name: id.into(), blocks }];
    song
}

/// A row that plays `song_id` with `arrangement_id`.
fn arranged_item(song_id: &str, arrangement_id: &str, count_in_bars: u8) -> SetlistItem {
    SetlistItem { arrangement_id: Some(arrangement_id.into()), ..item(song_id, count_in_bars, None, Transition::Stop) }
}

fn jump_block(block: &str, at: JumpAt) -> TransportCmd {
    TransportCmd::Jump(TransportJump { section_id: None, block_id: Some(block.into()), at })
}

fn seek_arr(position: u64) -> TransportCmd {
    TransportCmd::Seek(TransportSeek { position: None, arr_position: Some(position) })
}

/// A rig playing the first row of `set`, which plays `song` with its arrangement.
fn arr_rig(song: Song, row: SetlistItem) -> Rig {
    let mut rig = Rig::new(catalog(vec![song, arr_song("other")], vec![setlist("set", vec![row])]));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig
}

#[test]
fn an_arrangement_plays_its_blocks_in_order_splicing_only_where_the_song_jumps() {
    // a b a c: the two a blocks play the song's first bar twice, and b follows a1 without a gap.
    let blocks = vec![blk("a1", "a"), blk("b1", "b"), blk("a2", "a"), blk("c1", "c")];
    let mut rig = arr_rig(arranged(arr_song("arr"), "order", blocks), arranged_item("arr", "order", 0));
    rig.run(12_000);
    assert_eq!(rig.info().arr_length, Some(384_000));
    assert_eq!(rig.info().arr_position, Some(12_032));
    assert_eq!(rig.info().block.as_ref().map(|b| (b.id.clone(), b.index, b.count)), Some(("a1".into(), 0, 4)));
    rig.run(84_000);
    // b1 starts exactly where a1 ends: play on, one run, no splice.
    assert_eq!(rig.audio_at(95_999), vec![(SongKey(0), 95_999, 1.0)]);
    assert_eq!(rig.audio_at(96_000), vec![(SongKey(0), 96_000, 1.0)]);
    assert_eq!(rig.info().block.as_ref().map(|b| b.id.clone()), Some("b1".into()));
    rig.run(96_000);
    // a2 starts at the song's first bar, not at b1's end: a splice on the line, sample exact and equal power.
    let at = rig.audio_at(192_000);
    assert_eq!(at.len(), 2, "{at:?}");
    assert_eq!((at[0].1, at[1].1), (192_000, 0), "the old side and the new one");
    assert!((at[0].2 - 1.0).abs() < 1e-6 && at[1].2.abs() < 1e-6);
    let half = rig.audio_at(192_000 + 120);
    let power: f32 = half.iter().map(|a| a.2 * a.2).sum();
    assert!((power - 1.0).abs() < 1e-3, "equal power across the splice: {half:?}");
    assert!((half[0].2 - half[1].2).abs() < 1e-3, "both sides equal");
    assert_eq!(rig.info().block.as_ref().map(|b| b.id.clone()), Some("a2".into()));
    rig.run(96_000);
    // c1 starts at the song's bridge: the second splice.
    assert_eq!(rig.audio_at(288_000).iter().map(|a| a.1).collect::<Vec<_>>(), vec![96_000, 192_000]);
    rig.run(96_000);
    assert_eq!(rig.info().state, TransportState::Stopped);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![384_000], "the last block ends the item");
}

#[test]
fn an_arrangement_trims_its_blocks_on_the_sections_bar_lines() {
    // A two-bar section: from bar 2 to bar 2 plays its second bar only, one bar long.
    let s = song("bars", 0, &[(0, 120.0, 4, 4)], 192_000, &[("a", SectionKind::Verse, 0, 192_000)]);
    let mut only = blk("b1", "a");
    only.from_bar = Some(2);
    only.to_bar = Some(2);
    let mut rig = arr_rig(arranged(s.clone(), "trim", vec![only]), arranged_item("bars", "trim", 0));
    rig.run(12_000);
    assert_eq!(rig.info().arr_length, Some(96_000));
    assert_eq!(rig.audio_at(0), vec![(SongKey(0), 96_000, 1.0)], "bar 2, its first sample");
    rig.run(96_000);
    assert_eq!(rig.info().state, TransportState::Stopped, "the trim ends the item");
    // Bar 1 to the end of bar 1 keeps just the first bar.
    let mut first = blk("b1", "a");
    first.to_bar = Some(1);
    let mut rig = arr_rig(arranged(s, "trim", vec![first]), arranged_item("bars", "trim", 0));
    rig.run(96_128);
    assert_eq!(rig.info().state, TransportState::Stopped);
}

#[test]
fn early_beats_moves_the_splice_a_beat_early_on_both_sides_and_keeps_the_pickup() {
    // b twice, the second one a beat early: its splice lands a beat before b's bar, so the pickup plays.
    let mut early = blk("b2", "b");
    early.early_beats = 1;
    let blocks = vec![blk("b1", "b"), early];
    let mut rig = arr_rig(arranged(arr_song("arr"), "pickup", blocks), arranged_item("arr", "pickup", 0));
    rig.run(12_000);
    // b1 plays from its bar; then 72000 and 120000: the whole bar is kept in all.
    assert_eq!(rig.info().arr_length, Some(192_000));
    rig.run(72_000);
    let at = rig.audio_at(72_000);
    assert_eq!((at[0].1, at[1].1), (168_000, 72_000), "a beat early on both sides");
    rig.run(24_000);
    assert_eq!(rig.audio_at(96_000), vec![(SongKey(0), 96_000, 1.0)], "b's downbeat, on its line");
    rig.run(100_000);
    assert_eq!(rig.info().state, TransportState::Stopped);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![192_000]);
}

#[test]
fn the_count_in_runs_before_the_first_block() {
    let mut rig = arr_rig(arranged(arr_song("arr"), "a", vec![blk("a1", "a")]), arranged_item("arr", "a", 1));
    rig.run(200_000);
    // One bar of count-in: four clicks a beat apart, and the first block starts on the bar line (96000 after play).
    assert_eq!(rig.clicks(), vec![(0, true), (24_000, false), (48_000, false), (72_000, false)]);
    assert_eq!(rig.runs()[0].0, 96_000);
    assert_eq!(rig.audio_at(96_000), vec![(SongKey(0), 0, 1.0)]);
}

#[test]
fn a_jump_to_a_block_lands_on_it_and_a_section_jump_plays_its_nearest_block() {
    let blocks = vec![blk("a1", "a"), blk("b1", "b"), blk("a2", "a"), blk("c1", "c")];
    let mut rig = arr_rig(arranged(arr_song("arr"), "order", blocks), arranged_item("arr", "order", 0));
    rig.run(12_000);
    rig.cmd(jump_block("c1", JumpAt::Now)).unwrap();
    rig.run(12_000);
    assert_eq!(rig.info().block.as_ref().map(|b| b.id.clone()), Some("c1".into()));
    assert_eq!(rig.info().arr_position, Some(300_032));
    assert_eq!(rig.audio_at(13_000), vec![(SongKey(0), 192_968, 1.0)]);
    // A section jump with an arrangement plays the next block of that section; from c1 that is a2 behind it.
    rig.cmd(jump("a", JumpAt::Now)).unwrap();
    rig.run(1_000);
    assert_eq!(rig.info().block.as_ref().map(|b| b.id.clone()), Some("a2".into()));
    assert_eq!(rig.cmd(jump_block("nope", JumpAt::Now)), Err(ErrorCode::NotFound));
    assert_eq!(rig.cmd(jump_block("c1", JumpAt::Now)).is_ok(), true);
}

#[test]
fn a_repeat_once_and_keep_repeat_the_block_that_plays() {
    let blocks = vec![blk("a1", "a"), blk("c1", "c")];
    let mut rig = arr_rig(arranged(arr_song("arr"), "order", blocks), arranged_item("arr", "order", 0));
    rig.run(120_000);
    // Inside c1: a repeat of the block that plays splices back to its start at its end.
    assert_eq!(rig.info().block.as_ref().map(|b| b.id.clone()), Some("c1".into()));
    rig.cmd(repeat(RepeatMode::Once)).unwrap();
    rig.run(84_000);
    let at = rig.audio_at(192_000);
    assert_eq!(at.len(), 2, "the pass's splice");
    assert_eq!((at[0].1, at[1].1), (288_000, 192_000), "c1's end and its start");
    rig.run(100_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![288_000], "one more pass, then the item ends");
}

#[test]
fn a_section_end_jump_and_a_stop_go_to_the_end_of_the_block() {
    // The block keeps one bar of a two-bar section: section_end is the block's end, not the section's.
    let s = song("two", 0, &[(0, 120.0, 4, 4)], 192_000, &[("a", SectionKind::Verse, 0, 192_000)]);
    let mut bar1 = blk("a1", "a");
    bar1.to_bar = Some(1);
    let mut rig = arr_rig(arranged(s.clone(), "one", vec![bar1.clone()]), arranged_item("two", "one", 0));
    rig.run(12_032);
    rig.cmd(jump_block("a1", JumpAt::SectionEnd)).unwrap();
    rig.run(96_000);
    assert_eq!(rig.audio_at(96_000).len(), 2, "the jump lands on the block's end");
    // A stop waits for the same line.
    let mut rig = arr_rig(arranged(s, "one", vec![bar1]), arranged_item("two", "one", 0));
    rig.run(12_032);
    rig.cmd(stop(StopWhen::SectionEnd)).unwrap();
    rig.run(96_000);
    assert_eq!(rig.audio_at(95_999)[0].2, 1.0);
    let half = rig.audio_at(96_000 + 1200);
    assert!((half[0].2 - 0.5).abs() < 1e-3, "the 50 ms ramp starts on the block's end: {half:?}");
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![96_000 + 2400]);
}

#[test]
fn seek_by_arrangement_position_lands_inside_at_a_border_and_past_the_end() {
    let blocks = vec![blk("a1", "a"), blk("b1", "b")];
    let build = || arr_rig(arranged(arr_song("arr"), "ab", blocks.clone()), arranged_item("arr", "ab", 0));
    let mut rig = build();
    rig.run(1_024);
    rig.cmd(seek_arr(120_000)).unwrap();
    rig.run(1_024);
    assert_eq!(rig.info().arr_position, Some(121_024));
    assert_eq!(rig.info().block.as_ref().map(|b| b.id.clone()), Some("b1".into()));
    // The main run, after the old side of a splice (which comes first in the plan).
    let playing = |rig: &Rig, t: u64| rig.audio_at(t).last().map_or(0, |a| a.1);
    assert_eq!(playing(&rig, 1_024 + 128), 120_000 + 128, "block b, 24000 into it");
    rig.cmd(seek_arr(96_000)).unwrap();
    rig.run(1_024);
    assert_eq!(playing(&rig, 2_048 + 128), 96_000 + 128, "a border belongs to the block after it");
    assert_eq!(rig.cmd(seek(1_000)), Err(ErrorCode::BadMessage), "a song position is not it while one plays");
    let mut plain = grid_playing_from("verse", 0);
    plain.run(128);
    assert_eq!(plain.cmd(seek_arr(0)), Err(ErrorCode::NotFound), "no arrangement plays");
    let mut rig = build();
    rig.run(1_024);
    rig.cmd(seek_arr(500_000)).unwrap();
    rig.run(256);
    // Past the end clamps to the arrangement's length, which is the last block's end: the item ends there.
    assert_eq!(rig.info().state, TransportState::Stopped);
}

#[test]
fn bars_left_counts_the_bars_across_splices_and_tempo_changes() {
    let s = song(
        "tempo",
        0,
        &[(0, 120.0, 4, 4), (192_000, 60.0, 4, 4)],
        384_000,
        &[
            ("a", SectionKind::Verse, 0, 96_000),
            ("b", SectionKind::Chorus, 96_000, 192_000),
            ("c", SectionKind::Bridge, 192_000, 384_000),
        ],
    );
    let s = arranged(s, "abc", vec![blk("a1", "a"), blk("b1", "b"), blk("c1", "c")]);
    let rows = vec![arranged_item("tempo", "abc", 0), item("other", 0, None, Transition::Stop)];
    let mut rig = Rig::new(catalog(vec![s, arr_song("other")], vec![setlist("set", rows)]));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(40_000);
    rig.cmd(TransportCmd::Next).unwrap();
    // One bar of a, one of b, and one of c at half tempo: three bars to the arrangement's end.
    assert_eq!(rig.info().arr_length, Some(384_000), "{:?}", rig.info().block);
    let bars: Vec<Option<i32>> = rig
        .info()
        .queue
        .iter()
        .filter_map(|e| match e {
            QueueEntry::NextItem { bars_left, .. } => Some(*bars_left),
            _ => None,
        })
        .collect();
    assert_eq!(bars, vec![Some(3)]);
}

#[test]
fn a_crossfade_out_of_an_arrangement_starts_on_the_bar_before_its_last_block_ends() {
    let mut rows =
        vec![item_full("arr", Transition::Crossfade, Some(500), None), item("other", 0, None, Transition::Stop)];
    rows[0].arrangement_id = Some("ab".into());
    let s = arranged(arr_song("arr"), "ab", vec![blk("a1", "a"), blk("b1", "b")]);
    let mut rig = Rig::new(catalog(vec![s, arr_song("other")], vec![setlist("set", rows)]));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(108_000);
    // The item ends with block b1 at 192000: 500 ms before it is 168000, and the bar line at or before that is 96000.
    assert_eq!(rig.audio_at(95_999).len(), 1);
    assert_eq!(rig.audio_at(96_000).len(), 2, "the crossfade starts on bar 2");
    assert_eq!((rig.audio_at(96_000)[1].0, rig.audio_at(96_000)[1].1), (SongKey(1), 0));
}

#[test]
fn a_crossfade_longer_than_what_is_left_of_an_arrangement_ends_with_the_item() {
    // 15000 ms of crossfade asked for, 4 s of arrangement left: the fade lasts what the item has left, its shape
    // complete at the item's end, and no audio of the arrangement plays past it (CORE-API 11, 2026-11-30 player
    // phase 5).
    let mut rows =
        vec![item_full("arr", Transition::Crossfade, Some(15000), None), item("other", 0, None, Transition::Stop)];
    rows[0].arrangement_id = Some("ab".into());
    let s = arranged(arr_song("arr"), "ab", vec![blk("a1", "a"), blk("b1", "b")]);
    let mut rig = Rig::new(catalog(vec![s, arr_song("other")], vec![setlist("set", rows)]));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(196_000);
    // The item ends with its last block at 192000: nothing of it plays at that sample or after it.
    assert!(rig.audio_at(191_999).iter().any(|a| a.0 == SongKey(0)), "the item plays to its end");
    let out: Vec<_> = rig.audio_at(192_000).into_iter().filter(|a| a.0 == SongKey(0)).collect();
    assert!(out.is_empty(), "the arrangement's audio stops at its end: {out:?}");
    // The fade's shape runs out over the item: half way it is equal power (0.707), and almost silent at the end.
    let mid = rig.gain_of(96_000, SongKey(0));
    assert!((mid - 0.707).abs() < 0.02, "half way through the fade: {mid}");
    let last = rig.gain_of(191_999, SongKey(0));
    assert!(last < 0.02, "the fade reached the end of its shape: {last}");
}

#[test]
fn the_next_item_of_an_arrangement_is_queued_in_arrangement_time_after_a_stop() {
    // ca: the song's third bar then its first, so the arrangement's last block ends at the song's own 96000, the
    // position the playhead left 2 s ago. The queue lists the item's end in arrangement time, after the stop at the
    // block's end, not before it in the past (CORE-API 11, 2026-11-30 player phase 5).
    let mut rows = vec![item("arr", 0, None, Transition::Stop), item("other", 0, None, Transition::Stop)];
    rows[0].arrangement_id = Some("ca".into());
    let s = arranged(arr_song("arr"), "ca", vec![blk("c1", "c"), blk("a1", "a")]);
    let mut rig = Rig::new(catalog(vec![s, arr_song("other")], vec![setlist("set", rows)]));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(12_000);
    assert_eq!(rig.info().block.as_ref().map(|b| b.id.clone()), Some("c1".into()));
    // The engineer queues the next item, then a stop at the end of the block that plays.
    rig.cmd(TransportCmd::Next).unwrap();
    rig.cmd(stop(StopWhen::SectionEnd)).unwrap();
    let order: Vec<&str> = rig
        .info()
        .queue
        .iter()
        .map(|e| match e {
            QueueEntry::Stop { .. } => "stop",
            QueueEntry::NextItem { .. } => "next",
            other => panic!("another entry in the queue: {other:?}"),
        })
        .collect();
    assert_eq!(order, vec!["stop", "next"], "the item ends after the stop, in arrangement time");
}

#[test]
fn a_crossfade_into_an_arrangement_starts_at_its_first_block() {
    let mut rows = vec![item("other", 0, None, Transition::Crossfade), item("arr", 0, None, Transition::Stop)];
    rows[0].transition_ms = Some(500);
    rows[1].arrangement_id = Some("bc".into());
    let s = arranged(arr_song("arr"), "bc", vec![blk("b1", "b"), blk("c1", "c")]);
    let mut rig = Rig::new(catalog(vec![s, arr_song("other")], vec![setlist("set", rows)]));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    // `other` is 384000 long; 500 ms before its end the bar line at or before is 288000.
    rig.run(300_000);
    let at = rig.audio_at(288_000);
    assert_eq!(at.len(), 2, "{at:?}");
    assert_eq!((at[1].0, at[1].1), (SongKey(0), 96_000), "the incoming arrangement's first block");
    assert_eq!(rig.info().block.as_ref().map(|b| b.id.clone()), Some("b1".into()));
    assert_eq!(rig.info().arr_length, Some(192_000));
}

#[test]
fn a_start_section_plays_the_first_block_of_that_section() {
    let blocks = vec![blk("a1", "a"), blk("b1", "b"), blk("a2", "a")];
    let mut row = item("arr", 0, Some("b"), Transition::Stop);
    row.arrangement_id = Some("aba".into());
    let song = arranged(arr_song("arr"), "aba", blocks);
    let mut rig = Rig::new(catalog(vec![song, arr_song("other")], vec![setlist("set", vec![row])]));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(12_000);
    assert_eq!(rig.audio_at(0), vec![(SongKey(0), 96_000, 1.0)], "block b1's first sample");
    assert_eq!(rig.info().block.as_ref().map(|b| (b.id.clone(), b.index)), Some(("b1".into(), 1)));
}

#[test]
fn a_catalog_save_while_an_arrangement_plays_keeps_the_one_it_started_with() {
    let blocks = vec![blk("a1", "a"), blk("b1", "b"), blk("c1", "c")];
    let row = arranged_item("arr", "order", 0);
    let mut rig = Rig::new(catalog(vec![arranged(arr_song("arr"), "order", blocks)], vec![setlist("set", vec![row])]));
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(12_000);
    // The arrangement is saved again without b1: the block that plays keeps its span to its end.
    let shorter = vec![blk("a1", "a"), blk("c1", "c")];
    let row = arranged_item("arr", "order", 0);
    rig.m.set_catalog(catalog(vec![arranged(arr_song("arr"), "order", shorter)], vec![setlist("set", vec![row])]));
    rig.run(84_000);
    // The block that plays is the old arrangement's second one: the new catalog has no b1, and the item plays on.
    assert_eq!(rig.info().block.as_ref().map(|b| b.id.clone()), Some("b1".into()));
    assert_eq!(rig.audio_at(95_999), vec![(SongKey(0), 95_999, 1.0)]);
    rig.run(96_128);
    // A jump to b1, which the new arrangement does not have, is not_found; a1 still is.
    assert_eq!(rig.cmd(jump_block("b1", JumpAt::Now)), Err(ErrorCode::NotFound));
    rig.cmd(jump_block("a1", JumpAt::Now)).unwrap();
    rig.run(12_000);
    assert_eq!(rig.info().block.as_ref().map(|b| b.id.clone()), Some("a1".into()));
}

#[test]
fn the_catalog_view_lists_each_sections_times_and_each_arrangements_blocks_with_their_lengths() {
    let mut early = blk("b2", "b");
    early.early_beats = 1;
    let s = arranged(arr_song("arr"), "order", vec![blk("a1", "a"), early]);
    let saved: Vec<(String, u64, u64)> = s.sections.iter().map(|x| (x.id.clone(), x.start_sample, x.end_sample)).collect();
    let cat = catalog(vec![s], vec![]);
    let view = serde_json::to_value(cat.view()).unwrap();
    let shown: Vec<(String, u64, u64)> = view["songs"][0]["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x["id"].as_str().unwrap().into(), x["start_sample"].as_u64().unwrap_or(u64::MAX), x["end_sample"].as_u64().unwrap_or(u64::MAX)))
        .collect();
    assert_eq!(shown, saved, "each section's start and end (CORE-API 11, 2026-12-01)");
    let view = cat.view();
    let song = &view.songs[0];
    assert_eq!(song.arrangements.len(), 1);
    let arr = &song.arrangements[0];
    assert_eq!((arr.id.as_str(), arr.name.as_str()), ("order", "order"));
    assert_eq!(
        arr.blocks.iter().map(|b| (b.id.as_str(), b.section_id.as_str(), b.length_samples)).collect::<Vec<_>>(),
        vec![("a1", "a", 72_000), ("b2", "b", 120_000)]
    );
}

// ---- spoken cues (CORE-API 11, 2026-11-30 player phase 5) ----

/// A pack with every word of `wl_core::cues::WORDS`.
fn all_words() -> [bool; SLOTS] {
    [true; SLOTS]
}

/// A 4/4 song at 120 bpm from sample 0 (beat 24000, bar 96000): "verse" 4 bars, "chorus" 4, "bridge" 2, then "outro".
/// A section jump to "chorus" from "verse" lands 4 bars on; the bar before it is the verse's last.
fn cue_song() -> Song {
    use SectionKind::*;
    song(
        "cue",
        0,
        &[(0, 120.0, 4, 4)],
        3_840_000,
        &[
            ("verse", Verse, 0, 384_000),
            ("chorus", Chorus, 384_000, 768_000),
            ("bridge", Bridge, 768_000, 960_000),
            ("outro", Outro, 960_000, 3_840_000),
        ],
    )
}

/// One row over "cue", playing from "verse" with no count-in, its first stem sample at engine time 0.
fn cue_rig(songs: Vec<Song>, setlists: Vec<Setlist>) -> Rig {
    Rig::new(catalog(songs, setlists))
}

fn cue_list() -> Vec<Setlist> {
    vec![setlist("set", vec![item("cue", 0, Some("verse"), Transition::Stop)])]
}

#[test]
fn a_jump_accepted_three_bars_before_says_the_word_and_the_numbers_on_the_beats() {
    let mut rig = cue_rig(vec![cue_song()], cue_list());
    rig.cues_on(all_words());
    playing(&mut rig);
    rig.run(128);
    // The section end is 4 bars on: the last bar before the landing starts at song 288000, engine time 288000.
    rig.cmd(jump("chorus", JumpAt::SectionEnd)).unwrap();
    rig.run(400_000);
    assert_eq!(rig.cues(), vec![(288_000, "chorus"), (312_000, "2"), (336_000, "3"), (360_000, "4")]);
    // The guide ducks over 50 ms at the bar's first beat, stays silent, and comes back over the splice's 5 ms.
    assert_eq!(rig.guide_at(287_999), 1.0);
    assert!((rig.guide_at(288_000 + 1200) - 0.5).abs() < 1e-3, "half way down: {}", rig.guide_at(289_200));
    assert_eq!(rig.guide_at(300_000), 0.0);
    assert_eq!(rig.guide_at(383_999), 0.0);
    assert!((rig.guide_at(384_240) - 1.0).abs() < 1e-3, "back at the landing: {}", rig.guide_at(384_240));
    // The 5 ms splice fade runs on past the block the landing falls in: the guide never steps up at a block line.
    assert!((rig.guide_at(384_128) - 0.743).abs() < 0.01, "still ramping: {}", rig.guide_at(384_128));
    // Nothing plays on past the landing.
    assert_eq!(rig.cue_stops(), vec![(384_000, 240)]);
}

#[test]
fn the_cue_follows_a_six_eight_and_a_three_four_bar() {
    // 6/8 at 120 bpm: beat 24000, bar 144000. "verse" 2 bars, then "chorus".
    let six = song(
        "six",
        0,
        &[(0, 120.0, 6, 8)],
        576_000,
        &[("verse", SectionKind::Verse, 0, 288_000), ("chorus", SectionKind::Chorus, 288_000, 576_000)],
    );
    let mut rig = cue_rig(vec![six], vec![]);
    rig.cues_on(all_words());
    rig.cmd(cue("six", Some("verse"))).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(128);
    rig.cmd(jump("chorus", JumpAt::SectionEnd)).unwrap();
    rig.run(300_000);
    let six_beats = vec![
        (144_000, "chorus"),
        (168_000, "2"),
        (192_000, "3"),
        (216_000, "4"),
        (240_000, "5"),
        (264_000, "6"),
    ];
    assert_eq!(rig.cues(), six_beats);
    // 3/4 at 120 bpm: bar 72000. "verse" 2 bars, then "chorus".
    let three = song(
        "three",
        0,
        &[(0, 120.0, 3, 4)],
        288_000,
        &[("verse", SectionKind::Verse, 0, 144_000), ("chorus", SectionKind::Chorus, 144_000, 288_000)],
    );
    let mut rig = cue_rig(vec![three], vec![]);
    rig.cues_on(all_words());
    rig.cmd(cue("three", Some("verse"))).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(128);
    rig.cmd(jump("chorus", JumpAt::SectionEnd)).unwrap();
    rig.run(150_000);
    assert_eq!(rig.cues(), vec![(72_000, "chorus"), (96_000, "2"), (120_000, "3")]);
}

#[test]
fn a_jump_accepted_inside_the_last_bar_says_nothing_and_leaves_the_guide_alone() {
    let mut rig = cue_rig(vec![cue_song()], cue_list());
    rig.cues_on(all_words());
    playing(&mut rig);
    rig.run(128);
    // The verse's last bar runs 288000 .. 384000: accepted at 300000, its first beat is already past.
    rig.run(300_000);
    rig.cmd(jump("chorus", JumpAt::SectionEnd)).unwrap();
    rig.run(100_000);
    assert_eq!(rig.cues(), vec![]);
    assert!(rig.plans.iter().all(|(_, p)| p.guide.is_empty()), "the guide is never ducked");
}

#[test]
fn a_jump_at_section_end_says_the_word_of_the_section_it_lands_in() {
    // "bridge" starts a little after "verse" ends: the cue names the landing, not the bar it says it in.
    use SectionKind::*;
    let gapped = song(
        "gap",
        0,
        &[(0, 120.0, 4, 4)],
        1_536_000,
        &[("verse", Verse, 0, 384_000), ("bridge", Bridge, 400_000, 768_000), ("outro", Outro, 768_000, 1_536_000)],
    );
    let mut rig = Rig::new(catalog(vec![gapped], vec![setlist("set", vec![item("gap", 0, Some("verse"), Transition::Stop)])]));
    rig.cues_on(all_words());
    playing(&mut rig);
    rig.run(128);
    rig.cmd(jump("bridge", JumpAt::SectionEnd)).unwrap();
    rig.run(410_000);
    assert_eq!(rig.cues(), vec![(288_000, "bridge"), (312_000, "2"), (336_000, "3"), (360_000, "4")]);
    // The splice happens on the section's end line and plays the bridge's own start, off the grid: the guide comes
    // back at the splice.
    assert!((rig.guide_at(384_240) - 1.0).abs() < 1e-3, "back at the landing: {}", rig.guide_at(384_240));
    assert_eq!(rig.cue_stops(), vec![(384_000, 240)]);
}

#[test]
fn go_next_says_the_next_songs_first_word_in_the_bar_before_it() {
    use SectionKind::*;
    let first = cue_song();
    let mut second = song("next", 0, &[(0, 120.0, 4, 4)], 960_000, &[("intro", Intro, 0, 960_000)]);
    second.title = "Next".into();
    let list = setlist(
        "set",
        vec![item("cue", 0, Some("verse"), Transition::Crossfade), item("next", 0, None, Transition::Stop)],
    );
    let mut rig = Rig::new(catalog(vec![first, second], vec![list]));
    rig.cues_on(all_words());
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    // On a bar line: the crossfade starts one bar on, so the bar before it is a whole one.
    rig.run(96_000);
    rig.cmd(TransportCmd::GoNext(TransportGoNext { fade_ms: Some(500) })).unwrap();
    rig.run(100_000);
    assert_eq!(rig.cues(), vec![(96_000, "intro"), (120_000, "2"), (144_000, "3"), (168_000, "4")]);
    // The guide comes back at the landing, where the crossfade starts, with the 5 ms splice fade.
    assert_eq!((rig.guide_at(191_999), rig.guide_at(192_000), rig.guide_at(192_240)), (0.0, 0.0, 1.0));
    assert_eq!(rig.cue_stops(), vec![(192_000, 240)]);
}

#[test]
fn a_keep_repeat_says_the_word_before_its_first_way_back_only() {
    let mut rig = cue_rig(vec![cue_song()], cue_list());
    rig.cues_on(all_words());
    playing(&mut rig);
    rig.run(128);
    rig.cmd(TransportCmd::Repeat(TransportRepeat { mode: RepeatMode::Keep, section_id: None })).unwrap();
    // The verse ends at 384000 (the first way back) and plays again to 768000 (the second one).
    rig.run(800_000);
    assert_eq!(rig.cues(), vec![(288_000, "verse"), (312_000, "2"), (336_000, "3"), (360_000, "4")]);
}

#[test]
fn a_cancel_mid_cue_ends_the_words_and_brings_the_guide_back() {
    let mut rig = cue_rig(vec![cue_song()], cue_list());
    rig.cues_on(all_words());
    playing(&mut rig);
    rig.run(128);
    rig.cmd(jump("chorus", JumpAt::SectionEnd)).unwrap();
    rig.run(300_000);
    assert_eq!(rig.guide_at(298_000), 0.0);
    let at = rig.t;
    let id = rig.info().queue.first().map(QueueEntry::id).expect("the jump is queued");
    rig.cmd(TransportCmd::Cancel(TransportCancel { queue_id: id })).unwrap();
    rig.run(10_000);
    // The words stop in 50 ms and the guide comes back over 50 ms from the silence it was in.
    assert_eq!(rig.cue_stops().last().map(|s| s.1), Some(2400));
    assert_eq!(rig.guide_at(at), 0.0);
    assert!((rig.guide_at(at + 1200) - 0.5).abs() < 1e-3, "half way back: {}", rig.guide_at(at + 1200));
    assert_eq!(rig.guide_at(at + 2400), 1.0);
    assert_eq!(rig.cues(), vec![(288_000, "chorus")], "no number says on after the cancel");
}

#[test]
fn a_second_jump_replaces_the_running_cue() {
    use SectionKind::*;
    // Eight bars of verse (bar 96000): a press three bars before its end leaves room for a second one.
    let long = song(
        "long",
        0,
        &[(0, 120.0, 4, 4)],
        3_840_000,
        &[
            ("verse", Verse, 0, 768_000),
            ("chorus", Chorus, 768_000, 1_152_000),
            ("bridge", Bridge, 1_152_000, 1_344_000),
            ("outro", Outro, 1_344_000, 3_840_000),
        ],
    );
    let mut rig = Rig::new(catalog(vec![long], vec![setlist("set", vec![item("long", 0, Some("verse"), Transition::Stop)])]));
    rig.cues_on(all_words());
    playing(&mut rig);
    rig.run(128);
    rig.cmd(jump("chorus", JumpAt::SectionEnd)).unwrap();
    // Before the bar it would speak in, another press replaces it: the chorus is never said.
    rig.run(480_000);
    rig.cmd(jump("outro", JumpAt::SectionEnd)).unwrap();
    rig.run(200_000);
    assert_eq!(&rig.cues()[..], &[(672_000, "outro")], "the replaced cue says nothing");
    // Mid-cue, a third press: the words stop in 50 ms and the guide comes back, and no number says on.
    let at = rig.t;
    rig.cmd(jump("bridge", JumpAt::SectionEnd)).unwrap();
    rig.run(30_000);
    assert_eq!(&rig.cues()[..], &[(672_000, "outro")]);
    assert_eq!(rig.cue_stops().last().map(|s| s.1), Some(2400));
    assert_eq!(rig.guide_at(at), 0.0);
    assert_eq!(rig.guide_at(at + 2400), 1.0, "the guide comes back in 50 ms");
}

#[test]
fn a_tempo_change_before_the_cue_bar_keeps_the_beats_on_the_grid() {
    // 120 bpm to bar 3 (192000), then 60 bpm: the last bar before the landing is 192000 .. 384000, four beats of 48000.
    use SectionKind::*;
    let changing = song(
        "tempo",
        0,
        &[(0, 120.0, 4, 4), (192_000, 60.0, 4, 4)],
        1_536_000,
        &[("verse", Verse, 0, 384_000), ("chorus", Chorus, 384_000, 1_536_000)],
    );
    let mut rig =
        Rig::new(catalog(vec![changing], vec![setlist("set", vec![item("tempo", 0, Some("verse"), Transition::Stop)])]));
    rig.cues_on(all_words());
    playing(&mut rig);
    rig.run(128);
    rig.cmd(jump("chorus", JumpAt::SectionEnd)).unwrap();
    rig.run(396_000);
    assert_eq!(rig.cues(), vec![(192_000, "chorus"), (240_000, "2"), (288_000, "3"), (336_000, "4")]);
}

#[test]
fn an_arrangement_block_speaks_the_word_of_the_section_it_lands_in() {
    use SectionKind::*;
    let mut arranged = song("arr", 0, &[(0, 120.0, 4, 4)], 1_152_000, &[]);
    arranged.sections = vec![
        Section { id: "a".into(), kind: Verse, label: "a".into(), start_sample: 0, end_sample: 384_000 },
        Section { id: "b".into(), kind: Chorus, label: "b".into(), start_sample: 384_000, end_sample: 768_000 },
        Section { id: "c".into(), kind: Bridge, label: "c".into(), start_sample: 768_000, end_sample: 1_152_000 },
    ];
    let block = |id: &str, section: &str| ArrangementBlock {
        id: id.into(),
        section_id: section.into(),
        from_bar: None,
        to_bar: None,
        early_beats: 0,
    };
    arranged.arrangements = vec![Arrangement {
        id: "order".into(),
        name: "order".into(),
        blocks: vec![block("a1", "a"), block("b1", "b"), block("c1", "c")],
    }];
    let mut row = item("arr", 0, None, Transition::Stop);
    row.arrangement_id = Some("order".into());
    let mut rig = Rig::new(catalog(vec![arranged], vec![setlist("set", vec![row])]));
    rig.cues_on(all_words());
    playing(&mut rig);
    rig.run(128);
    // a1 ends at 384000; the jump lands in b1, whose section is the chorus, and the bar before it says so.
    rig.cmd(jump("b", JumpAt::SectionEnd)).unwrap();
    rig.run(396_000);
    assert_eq!(
        rig.cues(),
        vec![(288_000, "chorus"), (312_000, "2"), (336_000, "3"), (360_000, "4")]
    );
}

#[test]
fn a_section_that_plays_in_recorded_order_says_nothing() {
    let mut rig = cue_rig(vec![cue_song()], cue_list());
    rig.cues_on(all_words());
    playing(&mut rig);
    rig.run(128);
    rig.run(1_000_000);
    assert_eq!(rig.cues(), vec![]);
    assert!(rig.plans.iter().all(|(_, p)| p.guide.is_empty() && p.cue_stop.is_none()));
}

#[test]
fn cues_that_are_off_or_have_no_word_say_nothing() {
    let mut rig = cue_rig(vec![cue_song()], cue_list());
    playing(&mut rig);
    rig.run(128);
    // Cues off (no pack swapped in): nothing at all.
    rig.cmd(jump("chorus", JumpAt::SectionEnd)).unwrap();
    rig.run(400_000);
    assert_eq!(rig.cues(), vec![]);
    // A pack without the chorus word: the landing says nothing and the guide is not ducked.
    let mut present = all_words();
    present[SectionKind::Chorus.midi_code() as usize] = false;
    rig.cues_on(present);
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.run(100_000);
    rig.cmd(play()).unwrap();
    rig.run(128);
    rig.cmd(jump("chorus", JumpAt::SectionEnd)).unwrap();
    rig.run(400_000);
    assert_eq!(rig.cues(), vec![]);
    assert!(rig.plans.iter().all(|(_, p)| p.guide.is_empty()), "the guide is never ducked");
}

#[test]
fn a_verse_with_a_number_says_its_numbered_word_when_the_pack_has_it() {
    let mut numbered = cue_song();
    numbered.sections[0].label = "Verse 2".into();
    let list = || vec![setlist("set", vec![item("cue", 0, Some("verse"), Transition::Stop)])];
    let mut rig = Rig::new(catalog(vec![numbered.clone()], list()));
    rig.cues_on(all_words());
    playing(&mut rig);
    rig.run(128);
    rig.cmd(TransportCmd::Repeat(TransportRepeat { mode: RepeatMode::Once, section_id: None })).unwrap();
    rig.run(400_000);
    assert_eq!(rig.cues().first(), Some(&(288_000, "verse-2")), "the numbered word the pack has");
    // A pack without `verse-2` says the plain word of the same section.
    let mut present = all_words();
    present[10] = false;
    let mut rig = Rig::new(catalog(vec![numbered], list()));
    rig.cues_on(present);
    playing(&mut rig);
    rig.run(128);
    rig.cmd(TransportCmd::Repeat(TransportRepeat { mode: RepeatMode::Once, section_id: None })).unwrap();
    rig.run(400_000);
    assert_eq!(rig.cues().first(), Some(&(288_000, "verse")));
}

// ---- after the whole-range verification (CORE-API 11, 2026-11-30 "transport, after the whole-range verification") ----

/// A 32 s song at 120 bpm 4/4 from sample 0 (a bar is 96000 samples): a, b, c and d, four bars (384000) each.
fn four_sections(song_id: &str) -> Song {
    use SectionKind::*;
    song(
        song_id,
        0,
        &[(0, 120.0, 4, 4)],
        1_536_000,
        &[
            ("a", Verse, 0, 384_000),
            ("b", Chorus, 384_000, 768_000),
            ("c", Bridge, 768_000, 1_152_000),
            ("d", Outro, 1_152_000, 1_536_000),
        ],
    )
}

/// Song a (four sections) on the given row, then o (30 s).
fn then_o(first: SetlistItem) -> Arc<Catalog> {
    let rows = vec![first, item_full("o", Transition::Stop, None, None)];
    catalog(vec![four_sections("a"), long_song("o")], vec![setlist("set", rows)])
}

/// The same two songs with a's arrangement "x" playing `blocks`, on a row that names it.
fn then_o_arranged(transition: Transition, ms: Option<u32>, blocks: Vec<ArrangementBlock>) -> Arc<Catalog> {
    let first = SetlistItem { arrangement_id: Some("x".into()), ..item_full("a", transition, ms, None) };
    let rows = vec![first, item_full("o", Transition::Stop, None, None)];
    catalog(vec![arranged(four_sections("a"), "x", blocks), long_song("o")], vec![setlist("set", rows)])
}

/// A rig playing the first row of "set".
fn playing_rig(catalog: Arc<Catalog>) -> Rig {
    let mut rig = Rig::new(catalog);
    playing(&mut rig);
    rig
}

#[test]
fn a_jump_or_a_seek_past_the_items_end_section_plays_on_to_the_songs_end() {
    // The item ends after b, at 768000: the playhead lands past that, so the end no longer ends the song.
    for transition in [Transition::Stop, Transition::Crossfade] {
        for cmd in [jump("c", JumpAt::Bar), seek(1_000_000)] {
            let mut rig = playing_rig(then_o(item_full("a", transition, None, Some("b"))));
            rig.run_to(100_000);
            rig.cmd(cmd.clone()).unwrap();
            rig.run_to(300_000);
            let info = rig.info();
            assert_eq!(
                (info.state, info.song_id.as_deref()),
                (TransportState::Playing, Some("a")),
                "{transition:?} {cmd:?}: a plays on"
            );
            assert_eq!(rig.gain_of(rig.t - 1, SongKey(0)), 1.0, "at full level");
        }
    }
    // Jumped back before it, the item ends after b again.
    let mut rig = playing_rig(then_o(item_full("a", Transition::Stop, None, Some("b"))));
    rig.run_to(128);
    rig.cmd(jump("c", JumpAt::Now)).unwrap();
    rig.run_to(1_280);
    rig.cmd(jump("b", JumpAt::Now)).unwrap();
    rig.run_to(400_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![1_280 + 384_000], "b's end ends the item");
    // A song past its item's end plays to its own end.
    let mut rig = playing_rig(then_o(item_full("a", Transition::Stop, None, Some("b"))));
    rig.run_to(128);
    rig.cmd(jump("d", JumpAt::Now)).unwrap();
    rig.run_to(400_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![128 + 384_000], "the song's end");
}

#[test]
fn an_end_section_saved_while_the_item_plays_applies_from_its_next_start() {
    let ending = |end| then_o(item_full("a", Transition::Stop, None, end));
    let mut rig = playing_rig(ending(None));
    rig.run_to(800_000);
    // Saved to end after a, which has passed, and then after c, which is ahead: neither moves the end it started with.
    rig.m.set_catalog(ending(Some("a")));
    rig.run_to(802_000);
    assert_eq!(rig.info().state, TransportState::Playing, "the save never cuts the song");
    rig.m.set_catalog(ending(Some("c")));
    rig.run_to(1_540_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![1_536_000], "the end it started with");
    // The next start takes the saved one.
    rig.cmd(select("set", 0)).unwrap();
    let t = rig.t;
    rig.cmd(play()).unwrap();
    rig.run(1_160_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped).last(), Some(&(t + 1_152_000)), "after c");
}

#[test]
fn an_arrangement_chosen_while_the_item_plays_applies_from_its_next_start() {
    let choosing = |arrangement: Option<&str>| {
        let mut row = item_full("a", Transition::Stop, None, None);
        row.arrangement_id = arrangement.map(str::to_string);
        let song = arranged(four_sections("a"), "rev", vec![blk("b1", "b"), blk("a1", "a")]);
        catalog(vec![song, long_song("o")], vec![setlist("set", vec![row, item_full("o", Transition::Stop, None, None)])])
    };
    let mut rig = playing_rig(choosing(None));
    rig.run_to(800_000);
    rig.m.set_catalog(choosing(Some("rev")));
    rig.run_to(802_000);
    assert_eq!(rig.info().state, TransportState::Playing, "the save never cuts the song");
    rig.run_to(1_540_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![1_536_000], "the recording plays to its end");
    rig.cmd(select("set", 0)).unwrap();
    let t = rig.t;
    rig.cmd(play()).unwrap();
    rig.run(1_000);
    assert_eq!(rig.audio_at(t), vec![(SongKey(0), 384_000, 1.0)], "the next start plays the arrangement");
}

#[test]
fn a_repeat_that_keeps_repeating_holds_the_transition_until_it_goes_on() {
    // d (the last section) repeats: its pass ends at 1536000, after the crossfade's own start at 1248000.
    let mut rig = playing_rig(then_o(item_full("a", Transition::Crossfade, Some(5000), None)));
    rig.run_to(1_200_000);
    rig.cmd(repeat(RepeatMode::Keep)).unwrap();
    rig.run_to(1_700_000);
    assert_eq!(rig.info().song_id.as_deref(), Some("a"), "keep repeats until off");
    assert_eq!(song_starts(&rig), 1, "o never started");
    // Told to go on in its second pass (1536000 .. 1920000), the crossfade starts where the item's end calls for it.
    rig.cmd(repeat(RepeatMode::Off)).unwrap();
    rig.run_to(1_700_000);
    let o_started = TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) };
    rig.run_to(1_930_000);
    assert_eq!(rig.marker_times(o_started).len(), 1, "o starts once the repeat is off");
    // One more pass: the transition waits for the pass that goes on (1536000 + 96000 into it).
    let mut rig = playing_rig(then_o(item_full("a", Transition::Crossfade, Some(5000), None)));
    rig.run_to(1_200_000);
    rig.cmd(repeat(RepeatMode::Once)).unwrap();
    rig.run_to(1_930_000);
    assert_eq!(rig.marker_times(o_started), vec![1_536_000 + 96_000], "the second pass plays first");
    // A repeat on a section already played first jumps back at the next bar: the transition on that line is held too.
    let mut rig = playing_rig(then_o(item_full("a", Transition::Crossfade, Some(5000), None)));
    rig.run_to(1_200_000);
    let back = TransportRepeat { mode: RepeatMode::Keep, section_id: Some("b".into()) };
    rig.cmd(TransportCmd::Repeat(back)).unwrap();
    rig.run_to(1_300_000);
    assert_eq!(song_starts(&rig), 1, "o never started");
    assert_eq!(rig.info().section_id.as_deref(), Some("b"), "b repeats");
}

#[test]
fn a_fade_out_that_reaches_the_items_end_stops_and_starts_nothing() {
    let cases = [
        (Transition::Crossfade, Some(5000), 1_200_000, 8000),
        (Transition::Overlap, Some(5000), 1_200_000, 8000),
        (Transition::AutoNext, None, 1_300_000, 15_000),
        (Transition::ClickOn, None, 1_300_000, 15_000),
    ];
    for (transition, ms, at, fade_ms) in cases {
        let mut rig = playing_rig(then_o(item_full("a", transition, ms, None)));
        rig.run_to(at);
        rig.cmd(fade(Some(fade_ms))).unwrap();
        rig.run_to(1_700_000);
        assert_eq!(song_starts(&rig), 1, "{transition:?}: nothing starts while the tracks fade");
        assert_eq!(rig.audio_at(1_650_000), vec![], "{transition:?}");
        assert!(rig.clicks().is_empty(), "{transition:?}: no click starts");
        assert_eq!(rig.info().state, TransportState::Stopped, "{transition:?}: the fade ends in a stop");
        assert_eq!(rig.marker_times(TransportEvent::Stopped).len(), 1, "{transition:?}: one Stopped");
        let step = largest_step(&rig, 1_535_000, 4_000);
        assert!(step < 0.01, "{transition:?}: no step in the gain at the item's end: {step}");
    }
}

#[test]
fn a_stop_cuts_an_outgoing_song_left_sounding_when_nothing_else_plays() {
    // a crossfades over 15 s into a 2 s b, the last row: b ends at 768000 and a plays on its own curve.
    let b = song("b", 0, &[(0, 120.0, 4, 4)], 96_000, &[("all", SectionKind::Verse, 0, 96_000)]);
    let rows = vec![
        item_full("a", Transition::Crossfade, Some(15_000), None),
        item_full("b", Transition::Stop, None, None),
    ];
    let cat = catalog(vec![long_song("a"), b], vec![setlist("set", rows)]);
    for when in [StopWhen::Now, StopWhen::Bar, StopWhen::SectionEnd, StopWhen::Fade] {
        for with_click in [false, true] {
            let mut rig = playing_rig(cat.clone());
            rig.run_to(822_016);
            assert_eq!(rig.info().state, TransportState::Stopped);
            assert!(rig.gain_of(rig.t - 1, SongKey(0)) > 0.9, "the outgoing song still sounds");
            if with_click {
                rig.cmd(click(true, None, None)).unwrap();
            }
            let t = rig.t;
            rig.cmd(stop(when)).unwrap();
            rig.run(10_000);
            assert!(largest_step(&rig, t - 1, 5_000) < 0.01, "{when:?}: a ramp, never a step");
            assert_eq!(rig.audio_at(t + 2_400), vec![], "{when:?}, click {with_click}: silent 50 ms later");
            assert_eq!(rig.info().transition, None, "{when:?}");
            // The outgoing song's own click has been silent since the transition began: the ramp never brings it back.
            assert_eq!(rig.click_of(t, SongKey(0)), 0.0, "{when:?}");
        }
    }
}

/// A jump to d waits for a's end (384000), so the last bar before it (288000 .. 384000) says the cue; the playhead is
/// 30000 into that bar.
fn mid_cue() -> Rig {
    let mut rig = Rig::new(then_o(item_full("a", Transition::Stop, None, None)));
    rig.cues_on(all_words());
    playing(&mut rig);
    rig.run_to(10_000);
    rig.cmd(jump("d", JumpAt::SectionEnd)).unwrap();
    rig.run_to(288_000 + 30_000);
    assert_eq!(rig.guide_at(rig.t - 1), 0.0, "the cue has ducked the guide");
    rig
}

#[test]
fn a_command_or_a_save_inside_a_cues_bar_leaves_the_cue_running() {
    let words = vec![(288_000, "outro"), (312_000, "2"), (336_000, "3"), (360_000, "4")];
    let check = |mut rig: Rig, what: &str| {
        let t = rig.t;
        rig.run_to(384_000);
        assert_eq!(rig.cues(), words, "{what}");
        for at in (t..384_000).step_by(64) {
            assert_eq!(rig.guide_at(at), 0.0, "{what}: the guide stays down at {at}");
        }
        rig.run(1_000);
        assert_eq!(rig.guide_at(384_300), 1.0, "{what}: back after the landing");
        assert_eq!(rig.cue_stops(), vec![(384_000, 240)], "{what}: only the landing ends the words");
    };
    let mut rig = mid_cue();
    rig.cmd(TransportCmd::Next).unwrap();
    check(rig, "another command");
    // The same press again.
    let mut rig = mid_cue();
    rig.cmd(jump("d", JumpAt::SectionEnd)).unwrap();
    check(rig, "the same jump pressed again");
    // A save: a stem fader moved, and a new song that sorts first (every key moves).
    let mut rig = mid_cue();
    rig.catalog = then_o(item_full("a", Transition::Stop, None, None));
    rig.m.set_catalog(rig.catalog.clone());
    rig.cues_on(all_words());
    check(rig, "a save");
    let mut rig = mid_cue();
    let other = song("0", 0, &[(0, 120.0, 4, 4)], 96_000, &[]);
    let rows = vec![item_full("a", Transition::Stop, None, None), item_full("o", Transition::Stop, None, None)];
    rig.catalog = catalog(vec![other, four_sections("a"), long_song("o")], vec![setlist("set", rows)]);
    rig.m.set_catalog(rig.catalog.clone());
    rig.cues_on(all_words());
    check(rig, "a save that moves the song's key");
}

#[test]
fn a_cancelled_jump_that_said_no_cue_leaves_the_guide_alone() {
    // Pressed inside the last bar before its landing the jump says nothing: cancelling it has no duck to undo.
    let mut rig = Rig::new(then_o(item_full("a", Transition::Stop, None, None)));
    rig.cues_on(all_words());
    playing(&mut rig);
    rig.run_to(300_000);
    rig.cmd(jump("d", JumpAt::SectionEnd)).unwrap();
    rig.run_to(310_000);
    let id = rig.info().queue[0].id();
    rig.cmd(cancel(id)).unwrap();
    rig.run_to(330_000);
    assert!(rig.plans.iter().all(|(_, p)| p.guide.is_empty() && p.cue_stop.is_none()), "the guide is never touched");
}

#[test]
fn a_stop_queued_in_an_arrangement_wins_over_its_transition() {
    // c then a: the stop waits for c's end at the song's 1152000, past the song position the arrangement ends at
    // (a's end, 384000), but long before the item's end in arrangement time.
    let blocks = vec![blk("c1", "c"), blk("a1", "a")];
    for (when, at) in [(StopWhen::SectionEnd, 384_000), (StopWhen::Bar, 288_000)] {
        let mut rig = playing_rig(then_o_arranged(Transition::Crossfade, Some(10_000), blocks.clone()));
        rig.run_to(200_000);
        rig.cmd(stop(when)).unwrap();
        rig.run_to(600_000);
        assert_eq!(rig.info().state, TransportState::Stopped, "{when:?} wins");
        assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![at + 2_400], "{when:?}");
        assert_eq!(song_starts(&rig), 1, "{when:?}: o never starts");
    }
}

#[test]
fn a_press_whose_bar_line_is_past_the_block_waits_for_the_next_bar_of_the_arrangement() {
    // c1 ends a beat early (a1's pickup), 360000 in: the song's bar line at 1152000 is not in the arrangement, whose
    // next bar starts after that pickup, at 384000.
    let mut a1 = blk("a1", "b");
    a1.early_beats = 1;
    let blocks = vec![blk("c1", "c"), a1, blk("d1", "d")];
    let mut rig = playing_rig(then_o_arranged(Transition::Stop, None, blocks.clone()));
    rig.run_to(300_000);
    rig.cmd(stop(StopWhen::Bar)).unwrap();
    rig.run_to(400_000);
    assert_eq!(rig.audio_at(370_000), vec![(SongKey(0), 370_000, 1.0)], "the pickup plays");
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![384_000 + 2_400]);
    let mut rig = playing_rig(then_o_arranged(Transition::Stop, None, blocks.clone()));
    rig.run_to(300_000);
    rig.cmd(jump("d", JumpAt::Bar)).unwrap();
    rig.run_to(400_000);
    assert_eq!(rig.audio_at(390_000), vec![(SongKey(0), 1_152_000 + 6_000, 1.0)]);
    // A pass that repeats the block ends before that bar: the press acts where the pass ends.
    let mut rig = playing_rig(then_o_arranged(Transition::Stop, None, blocks));
    rig.run_to(300_000);
    rig.cmd(repeat(RepeatMode::Keep)).unwrap();
    rig.cmd(stop(StopWhen::Bar)).unwrap();
    rig.run_to(400_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![360_000 + 2_400]);
}

#[test]
fn the_outgoing_song_of_a_transition_plays_its_arrangements_blocks() {
    // a then d: the overlap starts at 288000, in block a; d follows at 384000 with a splice; the item ends at 768000.
    let blocks = || vec![blk("a1", "a"), blk("d1", "d")];
    let outgoing = |rig: &Rig, t: u64| -> Vec<(SongKey, u64, f32)> {
        rig.audio_at(t).into_iter().filter(|a| a.0 == SongKey(0)).collect()
    };
    for edited in [false, true] {
        let mut rig = playing_rig(then_o_arranged(Transition::Overlap, Some(10_000), blocks()));
        rig.run_to(300_000);
        assert_eq!(rig.info().transition.map(|t| t.from_song_id), Some("a".into()));
        if edited {
            // Saved without d, the outgoing song plays on in the arrangement it started with.
            rig.m.set_catalog(then_o_arranged(Transition::Overlap, Some(10_000), vec![blk("a1", "a")]));
        }
        rig.run_to(770_000);
        assert_eq!(outgoing(&rig, 383_999), vec![(SongKey(0), 383_999, 1.0)]);
        let at = outgoing(&rig, 384_120);
        assert_eq!(at.iter().map(|a| a.1).collect::<Vec<_>>(), vec![384_120, 1_152_120], "a splice into d: {at:?}");
        assert!((gain_sum_sq(&at) - 1.0).abs() < 1e-3, "equal power: {at:?}");
        assert_eq!(outgoing(&rig, 500_000), vec![(SongKey(0), 1_152_000 + 116_000, 1.0)], "it plays block d");
        assert_eq!(outgoing(&rig, 767_999), vec![(SongKey(0), 1_535_999, 1.0)], "to the item's end");
        assert!(rig.gain_of(768_240, SongKey(0)).abs() < 1e-3, "and ramps out over 5 ms");
        for t in [384_000u64, 384_100, 768_010] {
            assert_eq!(rig.click_of(t, SongKey(0)), 0.0, "{t}: no block of it brings its click back");
        }
        no_dropped_runs(&rig);
    }
    // A crossfade's share is the same on both sides of the splice.
    let mut rig = playing_rig(then_o_arranged(Transition::Crossfade, Some(10_000), blocks()));
    rig.run_to(770_000);
    for t in [384_010u64, 384_120, 384_230] {
        let want = crossfade_out(t, 288_000, 10_000);
        let power = gain_sum_sq(&outgoing(&rig, t)).sqrt();
        assert!((power - want).abs() < 1e-3, "{t}: {power} vs {want}");
    }
    // A press near the arrangement's end: its fade completes at the item's end, and no audio plays past it.
    let mut rig = playing_rig(then_o_arranged(Transition::Stop, None, blocks()));
    rig.run_to(600_000);
    rig.cmd(go_next(Some(15_000))).unwrap();
    rig.run_to(780_000);
    assert!(rig.gain_of(767_999, SongKey(0)) < 0.02, "the fade completes at the item's end");
    assert_eq!(outgoing(&rig, 768_000), vec![]);
}

#[test]
fn a_stop_inside_the_outgoing_songs_splice_never_steps_up() {
    // 1 ms into the outgoing song's splice from a into d, late in its crossfade: both sides end from the gain they
    // play at.
    let mut rig = playing_rig(then_o_arranged(
        Transition::Crossfade,
        Some(10_000),
        vec![blk("a1", "a"), blk("b1", "b"), blk("d1", "a")],
    ));
    // The item is 1152000 long: the crossfade runs 672000 .. 1152000 and the splice falls at 768000.
    rig.run_to(768_000);
    rig.run(128);
    let t = rig.t;
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.run(3_000);
    let before: f32 = rig.audio_at(t - 1).iter().filter(|a| a.0 == SongKey(0)).map(|a| a.2).sum();
    let after: f32 = rig.audio_at(t).iter().filter(|a| a.0 == SongKey(0)).map(|a| a.2).sum();
    assert!((before - after).abs() < 0.02, "{before} -> {after}");
    assert_eq!(rig.audio_at(t + 2_400), vec![]);
}

#[test]
fn saves_after_an_edit_of_the_playing_arrangement_keep_the_song_that_plays() {
    let edited = |second: &str| arranged(four_sections("m"), "x", vec![blk("a1", "a"), blk("b1", second), blk("c1", "c")]);
    let list = || {
        let row = SetlistItem { arrangement_id: Some("x".into()), ..item_full("m", Transition::Stop, None, None) };
        setlist("set", vec![row])
    };
    let mut rig = playing_rig(catalog(vec![edited("b"), long_song("z")], vec![list()]));
    rig.run_to(10_000);
    // The playing arrangement is edited, then a new song that sorts first is saved, twice over.
    rig.m.set_catalog(catalog(vec![edited("d"), long_song("z")], vec![list()]));
    rig.run_to(20_000);
    for first in ["a", "b"] {
        let songs = vec![long_song(first), edited("d"), long_song("z")];
        rig.m.set_catalog(catalog(songs, vec![list()]));
        rig.run_to(rig.t + 10_000);
        assert_eq!(rig.info().song_id.as_deref(), Some("m"));
        assert_eq!(rig.audio_at(rig.t - 1), vec![(SongKey(1), rig.t - 1, 1.0)], "m's audio, at its new key");
    }
    // It plays on in the blocks it started with, and its last one ends the item.
    rig.run_to(400_000);
    assert_eq!(rig.info().block.map(|b| b.id), Some("b1".into()));
    assert_eq!(rig.audio_at(rig.t - 1), vec![(SongKey(1), rig.t - 1, 1.0)]);
    rig.run_to(1_200_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![1_152_000]);
}

#[test]
fn a_fade_out_inside_a_crossfade_starts_from_the_gain_each_song_plays_at() {
    let mut rig = playing_rig(then_o(item_full("a", Transition::Crossfade, Some(5000), None)));
    rig.run_to(1_248_000 + 120_000);
    let t = rig.t;
    rig.cmd(fade(Some(3000))).unwrap();
    rig.run_to(t + 1_000);
    for song in [SongKey(0), SongKey(1)] {
        let (before, after) = (rig.gain_of(t - 1, song), rig.gain_of(t, song));
        assert!((before - after).abs() < 0.01, "{song:?} steps {before} -> {after}");
    }
}

#[test]
fn play_from_a_section_starts_a_setlist_item_at_that_section() {
    let from = |section: &str| TransportCmd::Play(TransportPlay { from_section: Some(section.into()) });
    let mut row = item_full("a", Transition::Stop, None, None);
    for start_section in [None, Some("c")] {
        row.start_section = start_section.map(str::to_string);
        let mut rig = Rig::new(then_o(row.clone()));
        rig.cmd(select("set", 0)).unwrap();
        rig.cmd(from("b")).unwrap();
        rig.run(1_000);
        assert_eq!(rig.audio_at(0), vec![(SongKey(0), 384_000, 1.0)], "from b, start section {start_section:?}");
    }
    // With an arrangement it is the first block of that section; a section none of its blocks plays is not_found.
    let blocks = vec![blk("d1", "d"), blk("b1", "b"), blk("b2", "b")];
    let mut rig = Rig::new(then_o_arranged(Transition::Stop, None, blocks));
    rig.cmd(select("set", 0)).unwrap();
    assert_eq!(rig.cmd(from("c")), Err(ErrorCode::NotFound));
    rig.cmd(from("b")).unwrap();
    rig.run(1_000);
    assert_eq!(rig.audio_at(0), vec![(SongKey(0), 384_000, 1.0)]);
    assert_eq!(rig.info().block.map(|b| b.index), Some(1));
}

#[test]
fn go_next_before_an_item_end_off_the_grid_starts_the_next_item_there() {
    // The item ends after a, which ends at 380000: 4000 samples before the bar line the press would wait for.
    let mut a = four_sections("a");
    a.sections[0].end_sample = 380_000;
    let rows = vec![item_full("a", Transition::Stop, None, Some("a")), item_full("o", Transition::Stop, None, None)];
    let cat = catalog(vec![a, long_song("o")], vec![setlist("set", rows)]);
    let o_started = TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) };
    let mut rig = playing_rig(cat.clone());
    rig.run_to(300_000);
    rig.cmd(go_next(None)).unwrap();
    rig.run_to(500_000);
    assert_eq!(rig.info().state, TransportState::Playing, "the accepted go_next was dropped");
    assert_eq!(rig.marker_times(o_started), vec![380_000]);
    // Not loaded there, the item ends and starts the next one, as a press past the item's end does.
    let mut rig = playing_rig(cat);
    rig.run_to(300_000);
    rig.hold = true;
    rig.cmd(go_next(None)).unwrap();
    rig.run_to(500_000);
    assert_eq!(rig.marker_times(o_started), vec![380_000]);
    // A section that repeats ends off the grid too: the press goes at the pass's end, never past it.
    let mut a = four_sections("a");
    a.sections[0].end_sample = 380_000;
    let rows = vec![item_full("a", Transition::Stop, None, None), item_full("o", Transition::Stop, None, None)];
    let mut rig = playing_rig(catalog(vec![a, long_song("o")], vec![setlist("set", rows)]));
    rig.run_to(300_000);
    rig.cmd(repeat(RepeatMode::Keep)).unwrap();
    rig.cmd(go_next(None)).unwrap();
    rig.run_to(500_000);
    assert_eq!(rig.marker_times(o_started), vec![380_000]);
}

#[test]
fn a_go_next_refused_at_the_end_of_a_pass_is_tried_at_the_next_passs_first_bar() {
    let mut rig = playing_rig(then_o(item_full("a", Transition::Stop, None, None)));
    rig.run_to(300_000);
    rig.hold = true;
    rig.cmd(repeat(RepeatMode::Keep)).unwrap();
    rig.cmd(go_next(None)).unwrap();
    rig.run_to(390_000);
    rig.hold = false;
    rig.run_to(500_000);
    let o_started = TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) };
    assert_eq!(rig.marker_times(o_started), vec![384_000 + 96_000], "the first bar line of the second pass");
}

#[test]
fn a_click_change_moves_the_stop_that_waits_to_the_new_grids_bar_line() {
    // As the start that waits (above): the stop queued for the bar line at 288000 goes with the new grid, to 360000.
    let mut rig = click_ended(ts_song("a", 4, 192_000), 0);
    rig.run(200_000);
    rig.cmd(stop(StopWhen::Bar)).unwrap();
    rig.cmd(click(true, Some(60.0), None)).unwrap();
    rig.run(400_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped).last(), Some(&360_000), "the new grid's bar line");
    assert_eq!(rig.clicks().last(), Some(&(312_000, false)), "the click runs to it");
    // A stop now stays now.
    let mut rig = click_ended(ts_song("a", 4, 192_000), 0);
    rig.run(200_000);
    let t = rig.t;
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.cmd(click(true, Some(60.0), None)).unwrap();
    rig.run(400_000);
    assert_eq!(rig.marker_times(TransportEvent::Stopped).last(), Some(&t));
}

#[test]
fn a_go_next_while_a_song_still_rises_never_steps_it() {
    // q (2 s) crossfades over 8 s into a: q runs out at 96000 and a goes on rising to 384000, where its own crossfade
    // is 0.7 of the way up at the bar line a press lands on (192000).
    let q = song("q", 0, &[(0, 120.0, 4, 4)], 96_000, &[("all", SectionKind::Verse, 0, 96_000)]);
    let rows = vec![
        item_full("q", Transition::Crossfade, Some(8000), None),
        item_full("a", Transition::Stop, None, None),
        item_full("o", Transition::Stop, None, None),
    ];
    let cat = catalog(vec![q, four_sections("a"), long_song("o")], vec![setlist("set", rows)]);
    let mut rig = playing_rig(cat);
    rig.run_to(120_000);
    rig.cmd(go_next(Some(5000))).unwrap();
    rig.run_to(400_000);
    let o_started = TransportEvent::SongStart { song: SongKey(2), setlist_index: Some(2) };
    let at = rig.marker_times(o_started)[0];
    assert!(rig.gain_of(at - 1, SongKey(1)) < 0.75, "a still rises: {}", rig.gain_of(at - 1, SongKey(1)));
    for t in at - 1..at + 2_000 {
        let (before, after) = (rig.gain_of(t, SongKey(1)), rig.gain_of(t + 1, SongKey(1)));
        assert!((before - after).abs() < 0.01, "{t}: {before} -> {after}");
    }
}

#[test]
fn a_transition_inside_a_splices_fade_in_never_steps_the_outgoing_song() {
    // The seek lands 100 samples before the crossfade's bar line: the crossfade starts 128 samples into the 240 of the
    // splice's fade-in, which goes on from there.
    let mut rig = playing_rig(then_o(item_full("a", Transition::Crossfade, Some(5000), None)));
    rig.run_to(100_096);
    let t = rig.t;
    rig.cmd(seek(1_247_900)).unwrap();
    rig.run(2_000);
    assert_eq!(rig.info().song_id.as_deref(), Some("o"), "the crossfade started");
    // The new side of the splice: the song's own gain there.
    let new_side = |at: u64| {
        rig.audio_at(at).iter().filter(|a| a.0 == SongKey(0) && a.1 >= 1_247_900).map(|a| a.2).sum::<f32>()
    };
    for at in t + 1..t + 400 {
        let (before, after) = (new_side(at - 1), new_side(at));
        assert!((after - before).abs() < 0.02, "{}: {before} -> {after}", at - t);
    }
    assert!((new_side(t + 240) - 1.0).abs() < 0.01, "the fade-in ends 5 ms after the splice");
    // The click rides the same fade-in, and its own ramp to silence from the transition's start.
    for at in t + 1..t + 400 {
        let (before, after) = (rig.click_of(at - 1, SongKey(0)), rig.click_of(at, SongKey(0)));
        assert!((after - before).abs() < 0.02, "{}: click {before} -> {after}", at - t);
    }
}

// ---- after the independent review (CORE-API 11, 2026-11-30 "transport, after the whole-range verification") ----

const O_STARTED: TransportEvent = TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) };

/// `then_o` with a as a re-import brings it: another length, other sections.
fn reimported(length: u64, sections: &[(&str, SectionKind, u64, u64)], first: SetlistItem) -> Arc<Catalog> {
    let a = song("a", 0, &[(0, 120.0, 4, 4)], length, sections);
    let rows = vec![first, item_full("o", Transition::Stop, None, None)];
    catalog(vec![a, long_song("o")], vec![setlist("set", rows)])
}

#[test]
fn a_queued_jump_lands_on_the_block_it_named_after_a_save_and_goes_when_that_block_is_gone() {
    let arr = |blocks| then_o_arranged(Transition::AutoNext, None, blocks);
    let abc = || vec![blk("a1", "a"), blk("b1", "b"), blk("c1", "c")];
    let dabc = || vec![blk("d1", "d"), blk("a1", "a"), blk("b1", "b"), blk("c1", "c")];
    // c1 is taken out while a jump to it waits for a1's end: the jump goes, the song plays the three blocks it started
    // with and o follows it.
    let mut rig = playing_rig(arr(abc()));
    rig.run_to(10_000);
    rig.cmd(jump_block("c1", JumpAt::SectionEnd)).unwrap();
    rig.m.set_catalog(arr(vec![blk("a1", "a"), blk("b1", "b")]));
    rig.run_to(20_000);
    assert_eq!((rig.info().pending, rig.info().queue), (None, vec![]), "c1 is gone, and the jump with it");
    rig.run_to(1_160_000);
    assert_eq!(rig.marker_times(O_STARTED), vec![1_152_000], "the song ends");

    // c1 moves in the list: pressed before that save, or after it and before a second one that puts another arrangement
    // in front of this one. The jump lands on c1 all the same, says its word, and o follows it, the last block.
    let second = || {
        let mut song = arranged(four_sections("a"), "x", dabc());
        song.arrangements.insert(0, Arrangement { id: "w".into(), name: "w".into(), blocks: vec![blk("b9", "b")] });
        let first = SetlistItem { arrangement_id: Some("x".into()), ..item_full("a", Transition::AutoNext, None, None) };
        let rows = vec![first, item_full("o", Transition::Stop, None, None)];
        catalog(vec![song, long_song("o")], vec![setlist("set", rows)])
    };
    for saved_first in [false, true] {
        let mut rig = Rig::new(arr(abc()));
        rig.cues_on(all_words());
        playing(&mut rig);
        rig.run_to(10_000);
        if saved_first {
            rig.m.set_catalog(arr(dabc()));
        }
        rig.cmd(jump_block("c1", JumpAt::SectionEnd)).unwrap();
        rig.run_to(20_000);
        rig.m.set_catalog(if saved_first { second() } else { arr(dabc()) });
        rig.run_to(30_000);
        let queued = Some(Pending::Jump { section_id: "c".into(), at_sample: 384_000 });
        assert_eq!(rig.info().pending, queued, "saved first: {saved_first}");
        rig.run_to(400_000);
        assert_eq!(rig.info().block.map(|b| b.id), Some("c1".into()), "saved first: {saved_first}");
        assert_eq!(rig.audio_at(399_000), vec![(SongKey(0), 768_000 + 15_000, 1.0)], "c1's audio");
        assert_eq!(rig.cues().first(), Some(&(288_000, "bridge")), "saved first: {saved_first}");
        rig.run_to(800_000);
        assert_eq!(rig.marker_times(O_STARTED), vec![768_000], "saved first: {saved_first}: the song ends");
    }
}

#[test]
fn a_transition_let_go_after_its_point_starts_on_the_next_bar_line_and_ends_with_the_item() {
    // a's 5 s transition is due at 1248000 and a ends at 1536000 (bar lines every 96000). d repeats from 1200000 on, its
    // second pass plays 1536000 .. 1920000; or the tracks fade out from there.
    let by_repeat = |transition, off: u64| {
        let mut rig = playing_rig(then_o(item_full("a", transition, Some(5000), None)));
        rig.run_to(1_200_000);
        rig.cmd(repeat(RepeatMode::Keep)).unwrap();
        rig.run_to(off);
        rig.cmd(repeat(RepeatMode::Off)).unwrap();
        rig.run_to(2_000_000);
        rig
    };
    let by_fade = |transition, unfade: u64| {
        let mut rig = playing_rig(then_o(item_full("a", transition, Some(5000), None)));
        rig.run_to(1_200_000);
        rig.cmd(fade(Some(15_000))).unwrap();
        rig.run_to(unfade);
        rig.cmd(TransportCmd::Unfade).unwrap();
        rig.run_to(1_600_000);
        rig
    };
    // An arrangement (b1, a1): due at 480000 of 768000, a1 repeats from 400000 and its second pass plays from 768000.
    let in_blocks = |off: u64| {
        let blocks = vec![blk("b1", "b"), blk("a1", "a")];
        let mut rig = playing_rig(then_o_arranged(Transition::Crossfade, Some(5000), blocks));
        rig.run_to(400_000);
        rig.cmd(repeat(RepeatMode::Keep)).unwrap();
        rig.run_to(off);
        rig.cmd(repeat(RepeatMode::Off)).unwrap();
        rig.run_to(1_200_000);
        rig
    };
    // A seek behind the point, 4.9 s before the end: the bar line after it.
    let mut sought = playing_rig(then_o(item_full("a", Transition::Crossfade, Some(5000), None)));
    sought.run_to(100_096);
    sought.cmd(seek(1_300_000)).unwrap();
    sought.run_to(400_000);
    let late = [
        ("repeat", by_repeat(Transition::Crossfade, 1_700_000), 1_728_000, 1_920_000),
        ("fade", by_fade(Transition::Crossfade, 1_300_000), 1_344_000, 1_536_000),
        ("blocks", in_blocks(768_000 + 150_000), 960_000, 1_152_000),
        ("seek", sought, 144_096, 336_096),
    ];
    for (what, rig, start, end) in late {
        assert_eq!(rig.marker_times(O_STARTED), vec![start], "{what}: the next bar line");
        // The crossfade is as long as what a has left: half way both are 3 dB down, and a is gone at its end.
        let mid = (start + end) / 2;
        for song in [SongKey(0), SongKey(1)] {
            let gain = rig.gain_of(mid, song);
            assert!((gain - 0.707).abs() < 0.01, "{what}: {song:?} half way: {gain}");
        }
        for at in end - 600..end + 300 {
            let (before, after) = (rig.gain_of(at - 1, SongKey(0)), rig.gain_of(at, SongKey(0)));
            assert!((before - after).abs() < 0.01, "{what}: {at}: {before} -> {after}");
        }
        assert!(rig.gain_of(end - 1, SongKey(0)) < 0.01, "{what}: a ends with its shape");
        assert!(rig.gain_of(end, SongKey(1)) > 0.999, "{what}: o is up");
    }
    // An overlap let go late plays both to the item's end from there.
    let rig = by_repeat(Transition::Overlap, 1_700_000);
    assert_eq!(rig.marker_times(O_STARTED), vec![1_728_000]);
    assert_eq!((rig.gain_of(1_919_999, SongKey(0)), rig.gain_of(1_919_999, SongKey(1))), (1.0, 1.0));
    // No bar line left before the end: a plays to it at full level and o follows, as auto_next does.
    let none_left = [
        ("repeat", by_repeat(Transition::Crossfade, 1_837_056), 1_920_000),
        ("overlap", by_repeat(Transition::Overlap, 1_837_056), 1_920_000),
        ("fade", by_fade(Transition::Crossfade, 1_450_000), 1_536_000),
        ("blocks", in_blocks(1_152_000 - 90_000), 1_152_000),
    ];
    for (what, rig, end) in none_left {
        assert_eq!(rig.marker_times(O_STARTED), vec![end], "{what}: o follows a's end");
        assert_eq!(rig.audio_at(end - 1).iter().map(|a| (a.0, a.2)).collect::<Vec<_>>(), vec![(SongKey(0), 1.0)], "{what}");
        assert_eq!(rig.gain_of(end + 300, SongKey(1)), 1.0, "{what}");
    }
    // A bar line a few samples before an end off the grid is no line to crossfade on: a is never cut in those samples.
    let first = item_full("a", Transition::Crossfade, Some(5000), None);
    let mut rig = playing_rig(reimported(1_536_100, &[("a", SectionKind::Verse, 0, 1_536_100)], first));
    rig.run_to(1_200_000);
    rig.cmd(fade(Some(15_000))).unwrap();
    rig.run_to(1_450_000);
    rig.cmd(TransportCmd::Unfade).unwrap();
    rig.run_to(1_600_000);
    assert_eq!(rig.marker_times(O_STARTED), vec![1_536_100]);
}

#[test]
fn a_longer_reimport_never_moves_the_end_of_the_song_that_plays() {
    use SectionKind::*;
    // d grows past a's end (1536000) and e is new behind it.
    let sections = [
        ("a", Verse, 0, 384_000),
        ("b", Chorus, 384_000, 768_000),
        ("c", Bridge, 768_000, 1_152_000),
        ("d", Outro, 1_152_000, 1_700_000),
        ("e", Tag, 1_700_000, 1_920_000),
    ];
    let row = |transition| item_full("a", transition, None, None);
    let longer = |transition| reimported(1_920_000, &sections, row(transition));
    let repeat_of = |section: &str| {
        TransportCmd::Repeat(TransportRepeat { mode: RepeatMode::Keep, section_id: Some(section.into()) })
    };
    // A target behind the end that plays is refused and changes nothing; one before it is taken.
    let mut rig = playing_rig(then_o(row(Transition::AutoNext)));
    rig.run_to(10_000);
    rig.m.set_catalog(longer(Transition::AutoNext));
    let past =
        [jump("e", JumpAt::Now), jump("e", JumpAt::Bar), seek(1_536_000), seek(1_800_000), looping("e", true), repeat_of("e")];
    for cmd in past {
        assert_eq!(rig.cmd(cmd.clone()), Err(ErrorCode::NotFound), "{cmd:?}");
        rig.run_to(rig.t + 1_000);
        let info = rig.info();
        assert_eq!((info.state, info.song_id.as_deref()), (TransportState::Playing, Some("a")), "{cmd:?}");
        assert_eq!(info.position, rig.t, "{cmd:?}: a plays on");
    }
    rig.cmd(seek(1_000_000)).unwrap();
    let end = rig.t + 536_000;
    rig.run_to(end + 1_000);
    assert_eq!(rig.marker_times(O_STARTED), vec![end], "a ends where its audio does");
    // Its next start takes the new end and everything before it.
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.run(3_000);
    rig.cmd(select("set", 0)).unwrap();
    rig.cmd(play()).unwrap();
    rig.run(1_000);
    rig.cmd(jump("e", JumpAt::Now)).unwrap();
    let t = rig.t;
    rig.run(230_000);
    assert_eq!(rig.marker_times(O_STARTED).last(), Some(&(t + 220_000)));

    // A repeat on the section that grew goes on at the end that plays, pressed before the save or after it.
    for pressed_first in [true, false] {
        let mut rig = playing_rig(then_o(row(Transition::AutoNext)));
        rig.run_to(1_200_000);
        if pressed_first {
            rig.cmd(repeat(RepeatMode::Keep)).unwrap();
        }
        rig.m.set_catalog(longer(Transition::AutoNext));
        if !pressed_first {
            rig.cmd(repeat(RepeatMode::Keep)).unwrap();
        }
        rig.run_to(1_600_000);
        assert_eq!(song_starts(&rig), 1, "pressed first: {pressed_first}: the repeat holds the song");
        assert_eq!(rig.info().position, 1_152_000 + (rig.t - 1_536_000), "pressed first: {pressed_first}");
    }

    // A jump that waits while the re-import takes its section behind that end is dropped.
    let mut rig = playing_rig(then_o(row(Transition::AutoNext)));
    rig.run_to(10_000);
    rig.cmd(jump("d", JumpAt::SectionEnd)).unwrap();
    let moved = [("a", Verse, 0, 384_000), ("d", Outro, 1_600_000, 1_920_000)];
    rig.m.set_catalog(reimported(1_920_000, &moved, row(Transition::AutoNext)));
    rig.run_to(20_000);
    assert_eq!((rig.info().pending, rig.info().queue), (None, vec![]));
    rig.run_to(1_540_000);
    assert_eq!(rig.marker_times(O_STARTED), vec![1_536_000]);
}

#[test]
fn a_shorter_reimport_leaves_the_outgoing_song_its_fade() {
    use SectionKind::*;
    // a's crossfade runs 1248000 .. 1488000; a re-import while it plays ends the new audio at 1300000.
    let row = || item_full("a", Transition::Crossfade, Some(5000), None);
    let mut rig = playing_rig(then_o(row()));
    rig.run_to(1_000_000);
    rig.m.set_catalog(reimported(1_300_000, &[("a", Verse, 0, 1_300_000)], row()));
    rig.run_to(1_500_000);
    assert_eq!(rig.marker_times(O_STARTED), vec![1_248_000]);
    for at in [1_290_000, 1_300_500, 1_400_000, 1_487_000] {
        let (got, want) = (rig.gain_of(at, SongKey(0)), crossfade_out(at, 1_248_000, 5000));
        assert!((got - want).abs() < 1e-3, "{at}: {got} vs {want}");
    }
}

#[test]
fn a_stop_in_a_crossfade_never_steps_a_songs_click() {
    for into in [480u64, 4_800, 120_000, 235_000] {
        let mut rig = crossfading(Transition::Crossfade, 5000);
        rig.run_to(1_152_000 + into);
        let t = rig.t;
        rig.cmd(stop(StopWhen::Now)).unwrap();
        rig.run(5_000);
        for song in [SongKey(0), SongKey(1)] {
            for at in t..t + 2_600 {
                let group = (rig.gain_of(at - 1, song) - rig.gain_of(at, song)).abs();
                let click = (rig.click_of(at - 1, song) - rig.click_of(at, song)).abs();
                assert!(group < 0.01 && click < 0.01, "{into}, {song:?}, {}: {group}, its click {click}", at - t);
            }
        }
        assert_eq!(rig.audio_at(t + 2_400), vec![], "{into}: silent 50 ms later");
    }
}

// ---- a start waits for its audio (CORE-API 11, 2026-11-30) ----

/// Three seconds: the most a start waits for its audio.
const LIMIT: u64 = 144_000;

/// The engine times starts began late at.
fn late_starts(rig: &Rig) -> Vec<u64> {
    rig.markers().into_iter().filter(|(_, e)| matches!(e, TransportEvent::StartLate { .. })).map(|(t, _)| t).collect()
}

/// Renders `frames` more with no start finding its audio: nothing plays or clicks, and the transport stays at
/// `position` in `state`.
fn waits(rig: &mut Rig, frames: u64, state: TransportState, position: u64) {
    let (runs, clicks, starts) = (rig.runs().len(), rig.clicks().len(), song_starts(rig));
    rig.unloaded = true;
    let until = rig.t + frames;
    while rig.t < until {
        rig.run(1_280);
        let info = rig.info();
        assert_eq!((info.state, info.position, info.waiting), (state, position, true), "at {}", rig.t);
    }
    assert_eq!((rig.runs().len(), rig.clicks().len(), song_starts(rig)), (runs, clicks, starts), "something began");
}

#[test]
fn a_start_waits_with_its_count_in_and_begins_whole_at_the_block_its_audio_is_ready() {
    // A cued song from a section, no count-in.
    let mut rig = Rig::new(grid_catalog());
    rig.run_to(1_280);
    rig.cmd(cue("grid", Some("verse"))).unwrap();
    rig.cmd(play()).unwrap();
    assert_eq!(rig.info().state, TransportState::Playing);
    waits(&mut rig, 6_400, TransportState::Playing, 384_000);
    assert_eq!(rig.info().section_id.as_deref(), Some("verse"));
    rig.unloaded = false;
    let t0 = rig.t;
    rig.run(6_400);
    assert_eq!(rig.audio_at(t0), vec![(SongKey(0), 384_000, 1.0)], "its first sample is on that block");
    assert_eq!(rig.marker_times(TransportEvent::SongStart { song: SongKey(0), setlist_index: None }), vec![t0]);
    assert_eq!(rig.info().position, 384_000 + 6_400);

    // A setlist item: its count-in waits too, and the pickup plays under it.
    let mut rig = Rig::new(fixture_catalog());
    rig.cmd(select("2026-11-29", 0)).unwrap();
    rig.run_to(1_280);
    rig.cmd(play()).unwrap();
    waits(&mut rig, 6_400, TransportState::CountIn, 0);
    rig.unloaded = false;
    let t0 = rig.t;
    rig.run(200_000);
    let clicks = vec![(t0, true), (t0 + 40_000, false), (t0 + 80_000, false), (t0 + 120_000, false)];
    assert_eq!(rig.clicks(), clicks, "the count-in begins there");
    assert_eq!(rig.audio_at(t0 + 112_000), vec![(SongKey(0), 0, 1.0)], "the pickup");
    assert_eq!(rig.audio_at(t0 + 160_000), vec![(SongKey(0), 48_000, 1.0)], "bar 1 lands on the count-in's end");

    // An arrangement from the first block of a section.
    let mut row = arranged_item("arr", "ca", 0);
    row.start_section = Some("a".into());
    let song = arranged(arr_song("arr"), "ca", vec![blk("c1", "c"), blk("a1", "a"), blk("b1", "b")]);
    let mut rig = arr_rig(song, row);
    waits(&mut rig, 6_400, TransportState::Playing, 0);
    assert_eq!(rig.info().block.map(|b| b.id).as_deref(), Some("a1"));
    assert_eq!(rig.info().arr_position, Some(96_000));
    rig.unloaded = false;
    let t0 = rig.t;
    rig.run(100_000);
    assert_eq!(rig.audio_at(t0), vec![(SongKey(0), 0, 1.0)]);
    assert_eq!(rig.info().block.map(|b| b.id).as_deref(), Some("b1"), "it plays its blocks on from there");
    assert!(late_starts(&rig).is_empty());
}

#[test]
fn the_transport_says_a_start_waits_exactly_while_it_does() {
    // Loaded: never, from the press on.
    let mut rig = Rig::new(grid_catalog());
    rig.cmd(cue("grid", Some("verse"))).unwrap();
    for _ in 0..2 {
        rig.cmd(play()).unwrap();
        assert!(!rig.info().waiting);
        for _ in 0..20 {
            rig.run(128);
            assert!(!rig.info().waiting, "at {}", rig.t);
        }
        rig.cmd(stop(StopWhen::Now)).unwrap();
        rig.run(12_800);
    }
    // Each end of a wait, and its beginning, is a change the desk hears of at once.
    let waits = |rig: &mut Rig| {
        rig.unloaded = true;
        rig.cmd(play()).unwrap();
        let t = rig.t;
        rig.run(128);
        assert!(rig.info().waiting);
        assert_eq!(rig.marker_times(TransportEvent::Changed).last(), Some(&(t + 127)));
        rig.run(1_280);
        assert!(rig.info().waiting);
        assert_eq!(rig.marker_times(TransportEvent::Changed).last(), Some(&(t + 127)), "one change");
    };
    waits(&mut rig);
    waits(&mut rig); // another play replaces it
    rig.unloaded = false;
    let t = rig.t;
    rig.run(128);
    assert!(!rig.info().waiting, "its audio came");
    assert!(rig.marker_times(TransportEvent::Changed).contains(&t));
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.run(12_800);
    waits(&mut rig);
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.run(128);
    assert!(!rig.info().waiting, "stopped");
    waits(&mut rig);
    rig.run(LIMIT);
    assert!(!rig.info().waiting, "it began after its 3 s");
    // A follower: from the block its song before ends in.
    let a = song("a", 0, &[(0, 120.0, 4, 4)], 200_060, &[("all", SectionKind::Verse, 0, 200_060)]);
    let rows = vec![item("a", 0, None, Transition::AutoNext), item("b", 0, None, Transition::Stop)];
    let mut rig = Rig::new(catalog(vec![a, short_song("b")], vec![setlist("set", rows)]));
    playing(&mut rig);
    rig.run_to(199_936);
    assert!(!rig.info().waiting);
    rig.unloaded = true;
    rig.run(128);
    assert!(rig.info().waiting);
    // A start the click waits for waits for its bar line, not for its audio.
    let mut rig = click_ended(ts_song("a", 4, 192_000), 0);
    rig.run(200_000);
    rig.unloaded = true;
    rig.cmd(play()).unwrap();
    rig.run(1_280);
    assert_eq!((rig.info().state, rig.info().waiting), (TransportState::Click, false));
    rig.run(100_000);
    assert_eq!((rig.info().state, rig.info().waiting), (TransportState::Playing, true));
}

#[test]
fn a_start_waits_three_seconds_at_most_and_then_begins_and_says_its_audio_is_late() {
    for (bars, state) in [(0, TransportState::Playing), (1, TransportState::CountIn)] {
        let list = setlist("set", vec![item("grid", bars, Some("verse"), Transition::Stop)]);
        let mut rig = Rig::new(catalog(vec![grid_song("grid")], vec![list]));
        rig.cmd(select("set", 0)).unwrap();
        rig.run_to(1_280);
        rig.cmd(play()).unwrap();
        waits(&mut rig, LIMIT - 1_280, state, 384_000);
        rig.run(200_000);
        let begins = 1_280 + LIMIT;
        let first = begins + bars as u64 * 96_000;
        assert_eq!(rig.runs()[0].0, first, "{bars} bars of count-in");
        assert_eq!(rig.audio_at(first), vec![(SongKey(0), 384_000, 1.0)], "it begins as if it was loaded");
        assert_eq!(rig.clicks().first().map(|c| c.0), (bars > 0).then_some(begins));
        assert_eq!(late_starts(&rig), vec![begins], "one warning");
    }
}

#[test]
fn an_auto_next_waits_from_the_song_end_for_its_audio_and_so_does_a_held_transition() {
    // a ends inside a block.
    let a = song("a", 0, &[(0, 120.0, 4, 4)], 200_060, &[("all", SectionKind::Verse, 0, 200_060)]);
    let rows = vec![item("a", 0, None, Transition::AutoNext), item("b", 0, None, Transition::Stop)];
    let build = || Rig::new(catalog(vec![a.clone(), short_song("b")], vec![setlist("set", rows.clone())]));
    let mut rig = build();
    playing(&mut rig);
    rig.run_to(204_800);
    assert_eq!(rig.audio_at(200_060), vec![(SongKey(1), 0, 1.0)], "loaded ahead it follows on the sample");
    for late in [false, true] {
        let mut rig = build();
        playing(&mut rig);
        rig.run_to(199_936);
        rig.unloaded = true;
        rig.run(2_560);
        assert_eq!(rig.audio_at(200_059), vec![(SongKey(0), 200_059, 1.0)], "a plays to its end");
        assert!(rig.audio_at(200_060).is_empty(), "b waits");
        assert_eq!((rig.info().song_id.as_deref(), rig.info().item_id.as_deref()), (Some("b"), Some("i2")));
        waits(&mut rig, 25_600, TransportState::Playing, 0);
        rig.unloaded = late;
        let begins = if late { 200_060 + LIMIT } else { rig.t };
        rig.run(150_000);
        assert_eq!(rig.marker_times(TransportEvent::SongStart { song: SongKey(1), setlist_index: Some(1) }), vec![begins]);
        assert_eq!(rig.audio_at(begins), vec![(SongKey(1), 0, 1.0)]);
        assert_eq!(late_starts(&rig).len(), late as usize);
        assert!(rig.marker_times(TransportEvent::Stopped).is_empty(), "the transport played on all the time");
    }
    // A transition held because b is not loaded: a plays to its end, and b still waits there.
    let mut rig = crossfading(Transition::Crossfade, 5000);
    rig.hold = true;
    rig.run_to(1_438_720);
    rig.unloaded = true;
    rig.run(2_560);
    assert!(rig.audio_at(1_440_000).is_empty());
    waits(&mut rig, 12_800, TransportState::Playing, 0);
    rig.unloaded = false;
    let t0 = rig.t;
    rig.run(1_280);
    assert_eq!(rig.audio_at(t0), vec![(SongKey(1), 0, 1.0)]);
}

#[test]
fn a_start_from_the_click_waits_on_its_bar_line_with_its_count_in() {
    for late in [false, true] {
        let mut rig = click_ended(ts_song("a", 4, 192_000), 1);
        rig.run(200_000);
        rig.cmd(play()).unwrap();
        rig.unloaded = true;
        rig.run_to(289_280);
        let grid = vec![(192_000, true), (216_000, false), (240_000, false), (264_000, false)];
        assert_eq!(rig.clicks(), grid, "the click ends on the bar line");
        waits(&mut rig, 25_600, TransportState::CountIn, 0);
        rig.unloaded = late;
        let begins = if late { 288_000 + LIMIT } else { rig.t };
        rig.run(300_000);
        let count_in: Vec<u64> = rig.clicks()[4..].iter().map(|c| c.0).collect();
        assert_eq!(count_in, vec![begins, begins + 24_000, begins + 48_000, begins + 72_000]);
        assert_eq!(rig.audio_at(begins + 96_000), vec![(SongKey(1), 0, 1.0)]);
        assert_eq!(late_starts(&rig).len(), late as usize);
    }
}

#[test]
fn every_stop_ends_a_start_that_waits_and_nothing_starts() {
    let stops = [stop(StopWhen::Now), stop(StopWhen::Bar), stop(StopWhen::SectionEnd), fade(Some(500)), fade(None)];
    for cmd in stops {
        // A play, an auto next and a start from the click, each waiting.
        let mut played = Rig::new(fixture_catalog());
        played.cmd(select("2026-11-29", 0)).unwrap();
        played.unloaded = true;
        played.cmd(play()).unwrap();
        played.run(2_560);
        let rows = vec![item("a", 0, None, Transition::AutoNext), item("b", 0, None, Transition::Stop)];
        let mut followed = Rig::new(catalog(vec![short_song("a"), short_song("b")], vec![setlist("set", rows)]));
        playing(&mut followed);
        followed.run_to(191_000);
        followed.unloaded = true;
        followed.run_to(195_000);
        let mut clicked = click_ended(ts_song("a", 4, 192_000), 1);
        clicked.run(200_000);
        clicked.cmd(play()).unwrap();
        clicked.unloaded = true;
        clicked.run_to(290_000);
        for mut rig in [played, followed, clicked] {
            assert_ne!(rig.info().state, TransportState::Stopped, "a start waits");
            let before = (rig.runs().len(), rig.clicks().len(), song_starts(&rig));
            let stopped = rig.marker_times(TransportEvent::Stopped).len();
            rig.cmd(cmd.clone()).unwrap_or_else(|e| panic!("{cmd:?}: {e:?}"));
            // The audio is ready in the very block the stop falls in.
            rig.unloaded = false;
            rig.run(300_000);
            assert_eq!((rig.runs().len(), rig.clicks().len(), song_starts(&rig)), before, "{cmd:?} starts nothing");
            assert_eq!(rig.info().state, TransportState::Stopped, "{cmd:?}");
            assert_eq!(rig.marker_times(TransportEvent::Stopped).len(), stopped + 1, "{cmd:?}");
            rig.cmd(play()).unwrap();
            rig.run(1_280);
            assert_ne!(rig.info().state, TransportState::Stopped, "{cmd:?}: the next play starts as usual");
        }
    }
    // A `fade_ms` is checked as ever.
    let mut rig = grid_playing_from("verse", 0);
    rig.unloaded = true;
    rig.run(1_280);
    assert_eq!(rig.cmd(fade(Some(499))), Err(ErrorCode::OutOfRange));
}

#[test]
fn while_a_start_waits_play_replaces_it_and_everything_else_is_as_while_a_song_counts_in() {
    let rows = vec![item("grid", 0, Some("verse"), Transition::Stop), item("other", 0, None, Transition::Stop)];
    let cat = catalog(vec![grid_song("grid"), grid_song("other")], vec![setlist("set", rows)]);
    let waiting = || {
        let mut rig = Rig::new(cat.clone());
        rig.unloaded = true;
        playing(&mut rig);
        rig.run(12_800);
        rig
    };
    // Another section: only that one starts, 3 s from its own press at the latest.
    let mut rig = waiting();
    rig.cmd(TransportCmd::Play(TransportPlay { from_section: Some("chorus".into()) })).unwrap();
    waits(&mut rig, LIMIT - 1_280, TransportState::Playing, 768_000);
    rig.run(12_800);
    assert_eq!(rig.runs()[0].0, 12_800 + LIMIT);
    assert_eq!((rig.runs()[0].1.song, rig.runs()[0].1.position), (SongKey(0), 768_000));
    assert_eq!(song_starts(&rig), 1);
    // A play that names nothing leaves the start that waits.
    let mut rig = waiting();
    let nope = TransportCmd::Play(TransportPlay { from_section: Some("nope".into()) });
    assert_eq!(rig.cmd(nope), Err(ErrorCode::NotFound));
    rig.unloaded = false;
    rig.run(1_280);
    assert_eq!(rig.audio_at(12_800), vec![(SongKey(0), 384_000, 1.0)]);
    // A row chosen while it waits is the next item, and play starts that row instead.
    let mut rig = waiting();
    rig.cmd(select("set", 1)).unwrap();
    assert!(matches!(&rig.info().queue[..], [QueueEntry::NextItem { index: 1, .. }]), "{:?}", rig.info().queue);
    assert_eq!(rig.info().song_id.as_deref(), Some("grid"), "the start that waits is still the first row's");
    rig.cmd(play()).unwrap();
    rig.unloaded = false;
    rig.run(1_280);
    assert_eq!(rig.audio_at(12_800), vec![(SongKey(1), 0, 1.0)]);
    assert_eq!(rig.info().item_id.as_deref(), Some("i2"));
    assert!(rig.info().queue.is_empty(), "{:?}", rig.info().queue);
    // Without that play the first row's start goes on.
    let mut rig = waiting();
    rig.cmd(select("set", 1)).unwrap();
    rig.unloaded = false;
    rig.run(1_280);
    assert_eq!(rig.audio_at(12_800), vec![(SongKey(0), 384_000, 1.0)]);
    // And a stop makes the chosen row the current one.
    let mut rig = waiting();
    rig.cmd(select("set", 1)).unwrap();
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.unloaded = false;
    rig.run(1_280);
    assert_eq!((rig.info().state, rig.info().item_id.as_deref()), (TransportState::Stopped, Some("i2")));
    // Nothing plays yet.
    let mut rig = waiting();
    for cmd in [
        jump("chorus", JumpAt::Bar),
        looping("verse", true),
        repeat(RepeatMode::Keep),
        seek(0),
        vamp(true),
        go_next(None),
        TransportCmd::Unfade,
        click(false, None, None),
    ] {
        assert_eq!(rig.cmd(cmd.clone()), Err(ErrorCode::NotPlaying), "{cmd:?}");
    }
    assert_eq!(rig.cmd(cue("other", None)), Err(ErrorCode::Busy));
    assert_eq!(rig.cmd(click(true, None, None)), Err(ErrorCode::Busy));
    rig.unloaded = false;
    rig.run(1_280);
    assert_eq!(rig.audio_at(12_800), vec![(SongKey(0), 384_000, 1.0)], "none of them touched it");
}

#[test]
fn a_save_while_a_start_waits_starts_what_was_saved_and_a_delete_drops_it() {
    let rows = || vec![item("grid", 1, Some("verse"), Transition::Stop), item("other", 0, None, Transition::Stop)];
    let list = setlist("set", rows());
    let waiting = || {
        let mut rig = Rig::new(catalog(vec![grid_song("grid"), grid_song("other")], vec![list.clone()]));
        rig.unloaded = true;
        playing(&mut rig);
        rig.run(12_800);
        rig
    };
    // Re-imported behind a song that sorts first: the verse is at 96000 now, and the song ends at 480000.
    let mut moved = grid_song("grid");
    moved.length_samples = 480_000;
    moved.sections = vec![Section { start_sample: 96_000, end_sample: 480_000, ..moved.sections[1].clone() }];
    let saved = catalog(vec![grid_song("0"), moved, grid_song("other")], vec![list.clone()]);
    let mut rig = waiting();
    rig.m.set_catalog(saved.clone());
    waits(&mut rig, 1_280, TransportState::CountIn, 96_000);
    rig.unloaded = false;
    let t0 = rig.t;
    rig.run(700_000);
    assert_eq!(rig.clicks().first().map(|c| c.0), Some(t0));
    assert_eq!(rig.audio_at(t0 + 96_000), vec![(SongKey(1), 96_000, 1.0)], "the verse as it is now");
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![t0 + 96_000 + 384_000], "to the end it has now");
    // The 3 s go on over the save.
    let mut rig = waiting();
    rig.m.set_catalog(saved.clone());
    rig.run(LIMIT);
    assert_eq!(late_starts(&rig), vec![LIMIT]);
    // A stop accepted just before the save stands.
    let mut rig = waiting();
    rig.cmd(stop(StopWhen::Now)).unwrap();
    rig.m.set_catalog(saved.clone());
    rig.unloaded = false;
    rig.run(200_000);
    assert_eq!((rig.info().state, rig.runs().len(), rig.clicks().len()), (TransportState::Stopped, 0, 0));
    // Its song, its row or its section is gone: nothing starts, and nothing stays armed.
    let gone_row = Setlist { items: vec![list.items[1].clone()], ..list.clone() };
    let mut no_verse = grid_song("grid");
    no_verse.sections.remove(1);
    for (what, gone) in [
        ("song", catalog(vec![grid_song("other")], vec![list.clone()])),
        ("row", catalog(vec![grid_song("grid"), grid_song("other")], vec![gone_row])),
        ("section", catalog(vec![no_verse, grid_song("other")], vec![list.clone()])),
    ] {
        let mut rig = waiting();
        rig.m.set_catalog(gone);
        assert_eq!((rig.info().state, rig.info().waiting), (TransportState::Stopped, false), "{what}");
        rig.unloaded = false;
        rig.run(300_000);
        assert_eq!((rig.info().state, rig.runs().len(), rig.clicks().len()), (TransportState::Stopped, 0, 0), "{what}");
        assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![12_800], "{what}: a stop");
        assert!(rig.marker_times(TransportEvent::Changed).contains(&12_800), "{what}");
    }
    // Deleted, but still in the catalog for what sounds.
    let mut rig = waiting();
    rig.m.set_catalog(catalog(vec![grid_song("other"), grid_song("grid")], vec![list.clone()]));
    rig.m.drop_start_from(1);
    rig.run(1_280);
    assert_eq!(rig.marker_times(TransportEvent::Stopped), vec![12_800]);
    // A start from the click whose section moved starts where that section is now.
    let mut rig = click_ended(ts_song("a", 4, 192_000), 0);
    rig.run(200_000);
    rig.cmd(TransportCmd::Play(TransportPlay { from_section: Some("all".into()) })).unwrap();
    let mut b = short_song("b");
    b.sections[0].start_sample = 96_000;
    let rows = vec![item_full("a", Transition::ClickOn, None, None), item("b", 0, None, Transition::Stop)];
    rig.m.set_catalog(catalog(vec![ts_song("a", 4, 192_000), b], vec![setlist("set", rows)]));
    rig.run(100_000);
    assert_eq!(rig.audio_at(288_000), vec![(SongKey(1), 96_000, 1.0)]);
}

#[test]
fn a_seek_lands_in_the_block_that_plays_that_arrangement_position_when_its_section_comes_twice() {
    // a b a: 202000 is 10000 into the second a.
    let song = arranged(arr_song("arr"), "aba", vec![blk("a0", "a"), blk("b1", "b"), blk("a2", "a")]);
    let mut rig = arr_rig(song, arranged_item("arr", "aba", 0));
    rig.run(1_280);
    // A repeat of the first a is not about the second one.
    rig.cmd(repeat(RepeatMode::Keep)).unwrap();
    rig.cmd(seek_arr(202_000)).unwrap();
    rig.run(1_280);
    let info = rig.info();
    assert_eq!(info.block.map(|b| b.id).as_deref(), Some("a2"));
    assert_eq!((info.arr_position, info.position), (Some(203_280), 11_280));
    assert_eq!(info.repeat, None);
    // From there the item has 86000 samples left.
    rig.run(90_000);
    assert_eq!(rig.info().state, TransportState::Stopped);
    assert_eq!(rig.audio_at(1_280 + 85_999).last().map(|a| a.1), Some(95_999));
}
