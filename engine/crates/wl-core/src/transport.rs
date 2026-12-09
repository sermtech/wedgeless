//! The transport (CORE-API 5.2, SONG-PACKAGE 4): a state machine that takes stage commands at a sample and tells
//! the audio engine, block by block, which song audio to play, where to splice, where the count-in clicks fall and
//! where stops ramp out.
//!
//! Clock: every `now` and `block_start` is the ENGINE clock (frames since the engine started, 48 kHz). The machine
//! maps it to song positions itself. wl-audio owns one machine on its audio thread: it calls `apply` for queued
//! commands at a block boundary, then `render` once per engine block, and follows the plan exactly.
//! Neither `render` nor `apply` allocates or frees (both run on the audio thread); a catalog the machine lets go of
//! waits in `take_released` for the caller to drop it elsewhere.

use crate::cues::{CueWordTable, CUE_BACK_MS, CUE_DUCK_MS, NO_WORD};
use crate::timing::{ms_to_samples, ArrBlock, ArrTimeline, CountInParts, Grid, Timeline};
use crate::types::limits::{
    BPM, CLICK_BEATS, CLICK_BEATS_DEFAULT, CLICK_BPM_DEFAULT, FADE_OUT_DEFAULT_MS, FADE_OUT_MS, SPLICE_FADE_MS,
    STOP_RAMP_MS, TRANSITION_DEFAULT_MS, TRANSITION_MS, UNFADE_MS,
};
use crate::types::{
    BlockInfo, CatalogArrangementBlockView, CatalogArrangementView, CatalogSectionView, CatalogSetlistView,
    CatalogSongView, CatalogView, ClickInfo, ErrorCode, JumpAt, Pending, QueueEntry, RepeatInfo, RepeatMode, Setlist,
    SetlistItem, Song, SongId, StopWhen, Transition, TransitionInfo, TransportClick, TransportCmd, TransportGoNext,
    TransportInfo, TransportJump, TransportPlay, TransportSeek, TransportState, TransportStop, SAMPLE_RATE,
};
use arrayvec::{ArrayString, ArrayVec};
use std::sync::Arc;

/// Most stem runs in one block plan: a transition (the outgoing song and the incoming one), a splice and a stop on
/// either of them, and the tails (CORE-API 11, 2026-11-30). A plan counts what it could not hold (`dropped`): the
/// tests of a transition assert it stays 0.
pub const MAX_RUNS: usize = 16;
/// Most count-in clicks starting in one block.
pub const MAX_CLICKS: usize = 4;
/// Most markers in one block.
pub const MAX_MARKERS: usize = 12;
/// Most spoken cue hits in one block (CORE-API 11, 2026-11-30 player phase 5).
pub const MAX_CUE_HITS: usize = 8;
/// Most guide-gain ramps in one block: a cue's duck and its way back never fall in the same block of a bar.
pub const MAX_GUIDE_RAMPS: usize = 2;
/// Most events one `apply` returns.
pub const MAX_APPLY_EVENTS: usize = 2;
/// Bytes of `by` the machine keeps (a longer name is cut at a character boundary; our reading).
pub const BY_CAPACITY: usize = 128;

/// What one accepted command caused (fixed capacity: `apply` runs on the audio thread).
pub type AppliedEvents = ArrayVec<TransportEvent, MAX_APPLY_EVENTS>;

/// A song in the catalog, by index. Valid only with the catalog it came from: when the engine swaps catalogs it
/// swaps its stem audio (keyed the same way) at the same block boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SongKey(pub u32);

/// What the transport can play: saved songs (with their grids and their arrangements laid out) and setlists. Built
/// off the audio thread from the library and swapped in whole (`set_catalog`). Drafts are never in it (SONG-PACKAGE 1).
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    /// `SongKey(i)` is `songs[i]`.
    pub songs: Vec<Arc<CatalogSong>>,
    pub setlists: Vec<Arc<Setlist>>,
}

#[derive(Clone, Debug)]
pub struct CatalogSong {
    pub song: Song,
    pub timeline: Timeline,
    /// The song's arrangements laid out, in the song's own order (CORE-API 11, 2026-11-30 player phase 5).
    pub arrangements: Vec<ArrTimeline>,
}

impl CatalogSong {
    pub fn new(song: Song, timeline: Timeline) -> Self {
        let arrangements = song.arrangements.iter().map(|a| ArrTimeline::new(&song, &timeline, a)).collect();
        CatalogSong { song, timeline, arrangements }
    }

    /// The song position an item starts at: with an arrangement, its first block of `start_section` (its first block
    /// when it names none), the early offset included; else that section's start, else 0 (CORE-API 11, 2026-11-30
    /// player phase 5). It is also the sample the engine checks in the page pool before it starts the item
    /// (2026-12-01).
    pub fn item_start(&self, item: &SetlistItem) -> u64 {
        let section = item.start_section.as_deref().and_then(|id| self.timeline.section_index(id));
        self.start_of(section, self.arrangement_of(item))
    }

    /// The song position a start from `section` plays, in the arrangement when there is one.
    fn start_of(&self, section: Option<usize>, arr: Option<&ArrTimeline>) -> u64 {
        if let Some(arr) = arr {
            let block = section.map_or(Some(0), |s| arr.block_of_section(s, 0));
            return block.and_then(|b| arr.blocks().get(b)).map_or(0, |b| b.start);
        }
        section.and_then(|s| self.timeline.sections().get(s)).map_or(0, |x| x.start_sample)
    }

    /// Where a row's `end_section` ends, if it names one this song has.
    fn end_section(&self, item: &SetlistItem) -> Option<u64> {
        let section = self.timeline.section_index(item.end_section.as_deref()?)?;
        Some(self.timeline.sections().get(section)?.end_sample)
    }

    /// The arrangement an item plays, if it names one this song has (CORE-API 11, 2026-11-30 player phase 5).
    fn arrangement_of(&self, item: &SetlistItem) -> Option<&ArrTimeline> {
        self.arrangements.get(self.arrangement_index(item)?)
    }

    fn arrangement_index(&self, item: &SetlistItem) -> Option<usize> {
        let id = item.arrangement_id.as_deref()?;
        self.arrangements.iter().position(|a| a.id() == id)
    }
}

impl Catalog {
    /// The key of a song id.
    pub fn song_key(&self, song_id: &str) -> Option<SongKey> {
        self.songs.iter().position(|s| s.song.id == song_id).map(|i| SongKey(i as u32))
    }

    pub fn song(&self, key: SongKey) -> Option<&Arc<CatalogSong>> {
        self.songs.get(key.0 as usize)
    }

    pub fn song_by_id(&self, song_id: &str) -> Option<&Arc<CatalogSong>> {
        self.songs.iter().find(|s| s.song.id == song_id)
    }

    pub fn setlist(&self, setlist_id: &str) -> Option<&Arc<Setlist>> {
        self.setlists.iter().find(|s| s.id == setlist_id)
    }

    /// The row of a setlist item (setlist index, item index).
    fn row(&self, item: (usize, u32)) -> Option<&SetlistItem> {
        self.setlists.get(item.0)?.items.get(item.1 as usize)
    }

    fn setlist_index(&self, setlist_id: &str) -> Option<usize> {
        self.setlists.iter().position(|s| s.id == setlist_id)
    }

    /// The `catalog` of the leader's and the engineer's `state` (CORE-API 11).
    pub fn view(&self) -> CatalogView {
        let songs = self
            .songs
            .iter()
            .map(|c| {
                let s = &c.song;
                CatalogSongView {
                    id: s.id.clone(),
                    title: s.title.clone(),
                    artist: s.artist.clone(),
                    key: s.key.clone(),
                    bpm: s.tempo_map.first().map(|e| e.bpm),
                    length_samples: s.length_samples,
                    sections: s
                        .sections
                        .iter()
                        .map(|x| CatalogSectionView {
                            id: x.id.clone(),
                            kind: x.kind,
                            label: x.label.clone(),
                            start_sample: x.start_sample,
                            end_sample: x.end_sample,
                        })
                        .collect(),
                    arrangements: c
                        .arrangements
                        .iter()
                        .map(|a| CatalogArrangementView {
                            id: a.id().to_string(),
                            name: s
                                .arrangements
                                .iter()
                                .find(|x| x.id == a.id())
                                .map(|x| x.name.clone())
                                .unwrap_or_default(),
                            blocks: a
                                .blocks()
                                .iter()
                                .map(|b| CatalogArrangementBlockView {
                                    id: b.id.clone(),
                                    section_id: s.sections[b.section].id.clone(),
                                    length_samples: b.end - b.start,
                                })
                                .collect(),
                        })
                        .collect(),
                }
            })
            .collect();
        let setlists = self.setlists.iter().map(|s| CatalogSetlistView { id: s.id.clone(), name: s.name.clone() }).collect();
        CatalogView { songs, setlists }
    }
}

/// How a run's shape moves across its frames. The progress `p` goes linearly from `from` to `to` (each 0..=1) across
/// the run's `len` frames; frame i has p = from + (to - from) * i / len. Gain at p:
/// `Unity` 1; `EqualPowerIn` sin(p * pi / 2); `EqualPowerOut` cos(p * pi / 2); `RampOut` 1 - p.
/// A 5 ms splice (240 samples) spans blocks: each block's run carries its share of the progress. The song's own gain
/// (a fade out or an unfade) rides beside the shape, in `StemRun::level`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fade {
    Unity,
    /// The new position's side of a splice crossfade (SONG-PACKAGE 4: 5 ms, equal power).
    EqualPowerIn { from: f32, to: f32 },
    /// The old position's side of a splice crossfade.
    EqualPowerOut { from: f32, to: f32 },
    /// A stop: 50 ms ramp to silence (linear: our reading).
    RampOut { from: f32, to: f32 },
}

impl Fade {
    /// The gain at frame `i` of a run of `len` frames (see the type docs).
    pub fn gain_at(self, i: u32, len: u32) -> f32 {
        let progress = |from: f32, to: f32| from + (to - from) * (i as f32 / len.max(1) as f32);
        match self {
            Fade::Unity => 1.0,
            Fade::EqualPowerIn { from, to } => (progress(from, to) * std::f32::consts::FRAC_PI_2).sin(),
            Fade::EqualPowerOut { from, to } => (progress(from, to) * std::f32::consts::FRAC_PI_2).cos(),
            Fade::RampOut { from, to } => 1.0 - progress(from, to),
        }
    }

    /// The same shape continuing `next` (progress joins up), for merging adjacent runs.
    fn join(self, next: Fade) -> Option<Fade> {
        match (self, next) {
            (Fade::Unity, Fade::Unity) => Some(Fade::Unity),
            (Fade::EqualPowerIn { from, to }, Fade::EqualPowerIn { from: f2, to: t2 }) if to == f2 => {
                Some(Fade::EqualPowerIn { from, to: t2 })
            }
            (Fade::EqualPowerOut { from, to }, Fade::EqualPowerOut { from: f2, to: t2 }) if to == f2 => {
                Some(Fade::EqualPowerOut { from, to: t2 })
            }
            (Fade::RampOut { from, to }, Fade::RampOut { from: f2, to: t2 }) if to == f2 => {
                Some(Fade::RampOut { from, to: t2 })
            }
            _ => None,
        }
    }
}

/// Play every stem of `song` from song position `position` into block frames `frame .. frame + len`, with `fade` for
/// its group buses and `click` for its click and guide buses. Runs that overlap in a block (a splice, a transition)
/// are summed. Frames that no run covers are silent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StemRun {
    pub song: SongKey,
    /// First frame in the block.
    pub frame: u32,
    pub len: u32,
    /// Song position of the run's first frame.
    pub position: u64,
    /// The group buses' shape: a splice crossfade, else unity.
    pub fade: Fade,
    /// The click and guide buses' shape: the splice only. A crossfade or an overlap never fades them (CORE-API 11,
    /// 2026-11-30), so a transition's two sides give them different shapes.
    pub click: Fade,
    /// The song's own gain (a fade out or an unfade) at the run's first and last frame, interpolated across it. It
    /// belongs to the song, so both sides of a splice carry it and the gain stays continuous (CORE-API 11,
    /// 2026-11-30).
    pub level: (f32, f32),
    /// The crossfade's share of the group buses at the run's first and last frame: equal power out for the outgoing
    /// song, equal power in for the incoming one; (1, 1) when no transition runs (CORE-API 11, 2026-11-30). The
    /// click and guide buses ignore it.
    pub transition: (f32, f32),
}

impl StemRun {
    /// The gain of this run's frame `i` of `len` on its group buses: its shape times the song's own gain and the
    /// transition's share.
    pub fn gain_at(&self, i: u32, len: u32) -> f32 {
        self.fade.gain_at(i, len) * lerp(self.level, i, len) * lerp(self.transition, i, len)
    }

    /// The gain of this run's frame `i` of `len` on its click and guide buses.
    pub fn click_gain_at(&self, i: u32, len: u32) -> f32 {
        self.click.gain_at(i, len) * lerp(self.level, i, len)
    }
}

/// A gain at frame `i` of a run of `len` frames, interpolated from its first and last frame.
fn lerp(pair: (f32, f32), i: u32, len: u32) -> f32 {
    let p = if len == 0 { 0.0 } else { (i as f32 / len as f32).min(1.0) };
    pair.0 + (pair.1 - pair.0) * p
}

/// How far engine time `t` is into the `len` frames from `t0`, 0..1.
fn elapsed(t: u64, t0: u64, len: u64) -> f64 {
    (t.saturating_sub(t0) as f64 / len.max(1) as f64).min(1.0)
}

/// A length in samples as whole milliseconds.
fn samples_to_ms(samples: u64) -> u32 {
    (samples * 1000 / SAMPLE_RATE as u64) as u32
}

/// A synthesised count-in click starting at block frame `frame` (routed like `click`: ears only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClickHit {
    pub frame: u32,
    /// The first beat of a bar.
    pub accent: bool,
}

/// A spoken cue word starting at block frame `frame`: its slot in the pack (`wl_core::cues::WORDS`), which the audio
/// engine turns into the pack's audio (CORE-API 11, 2026-11-30 player phase 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CueHit {
    pub word: u8,
    pub frame: u32,
}

/// The guide's own gain over one block (CORE-API 11, 2026-11-30 player phase 5): it ramps from `from` to `to` over
/// `len` frames from `frame` (equal power when `power`, else linear), and holds wherever no ramp covers a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuideRamp {
    pub frame: u32,
    pub len: u32,
    pub from: f32,
    pub to: f32,
    pub power: bool,
}

/// Where the cue words stop, over `len` frames from `frame`: a cancel or a newer press (50 ms), the landing (the 5 ms
/// splice fade), so no word plays on past it (CORE-API 11, 2026-11-30 player phase 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CueStop {
    pub frame: u32,
    pub len: u32,
}

/// Something that happened, for pushes and MIDI cues.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportEvent {
    /// Something `info()` shows changed: push `transport` now (CORE-API 5.4).
    Changed,
    /// A song started (its first stem sample after the count-in): MIDI Program Change (MIDI.md 3).
    SongStart { song: SongKey, setlist_index: Option<u32> },
    /// A section started, also after a jump or loop: MIDI section and kind CCs (MIDI.md 3).
    SectionStart { song: SongKey, index: u32 },
    /// Playback stopped: the stop ramp ended, the song ended with transition `stop`, or a save dropped a start that waited
    /// for its audio. MIDI stop CC.
    Stopped,
    /// A start began after its 3 s without all of its audio (CORE-API 11, 2026-11-30): a warn alert.
    StartLate { song: SongKey },
}

/// An event at block frame `frame`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marker {
    pub frame: u32,
    pub event: TransportEvent,
}

/// What the engine does in one block. Empty = silence (stopped).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RenderPlan {
    pub runs: ArrayVec<StemRun, MAX_RUNS>,
    pub clicks: ArrayVec<ClickHit, MAX_CLICKS>,
    pub markers: ArrayVec<Marker, MAX_MARKERS>,
    /// The block's spoken cue words, and the guide's own gain curve while they play (CORE-API 11, 2026-11-30 player
    /// phase 5).
    pub cues: ArrayVec<CueHit, MAX_CUE_HITS>,
    pub guide: ArrayVec<GuideRamp, MAX_GUIDE_RAMPS>,
    /// The cue words stop here, when a cancel or the landing falls in this block.
    pub cue_stop: Option<CueStop>,
    /// The song that plays (a transition's incoming one): the stem meters show its stems, never the outgoing one's
    /// (CORE-API 11, 2026-11-30).
    pub main: Option<SongKey>,
    /// Runs a full plan could not hold. The capacities cover a transition, a splice and a stop; anything else is a
    /// bug, and the transport's tests assert it stays 0.
    pub dropped: u32,
}

impl RenderPlan {
    /// Adds a run, joining it to a run it continues (same song, frames, positions and gains back to back, fade
    /// progress continuous). A full plan counts the run as dropped (never panics).
    fn push_run(&mut self, run: StemRun) {
        if run.len == 0 {
            return;
        }
        for prev in self.runs.iter_mut().rev() {
            let continues = prev.song == run.song
                && prev.frame + prev.len == run.frame
                && prev.position + prev.len as u64 == run.position
                && prev.level.1 == run.level.0
                && prev.transition.1 == run.transition.0;
            if continues {
                if let (Some(fade), Some(click)) = (prev.fade.join(run.fade), prev.click.join(run.click)) {
                    prev.len += run.len;
                    prev.fade = fade;
                    prev.click = click;
                    prev.level.1 = run.level.1;
                    prev.transition.1 = run.transition.1;
                    return;
                }
            }
        }
        if self.runs.try_push(run).is_err() {
            self.dropped += 1;
        }
    }

    fn mark(&mut self, frame: u32, event: TransportEvent) {
        if event == TransportEvent::Changed
            && self.markers.iter().any(|m| m.frame == frame && m.event == TransportEvent::Changed)
        {
            return;
        }
        let _ = self.markers.try_push(Marker { frame, event });
    }

    /// Adds a guide gain ramp over block frames `frame .. frame + len`; a full plan drops it (a bars' worth of beats
    /// never fills one).
    fn push_guide(&mut self, frame: u32, len: u32, from: f32, to: f32, power: bool) {
        if len == 0 {
            return;
        }
        let _ = self.guide.try_push(GuideRamp { frame, len, from, to, power });
    }
}

/// A song's own gain over time: a fade out, an unfade, and the fade-in of a splice it just landed from (CORE-API 11,
/// 2026-11-30). The incoming song of a transition and the outgoing one each have their own.
#[derive(Clone, Copy, Debug, Default)]
struct Gains {
    /// The new side of a splice crossfade started here.
    fade_in: Option<u64>,
    /// `transport.stop {when: "fade"}` in progress: every stem fades to silence over its own length, then stops.
    fade: Option<FadeRun>,
    /// `transport.unfade` in progress: the gain goes back from the one the fade reached to full.
    unfade: Option<Unfade>,
}

impl Gains {
    /// The song's own gain at engine time `t`: its fade out, else its unfade, else full.
    fn level(&self, t: u64) -> f32 {
        match (self.fade, self.unfade) {
            (Some(f), _) => f.gain(t),
            (None, Some(u)) => u.gain(t),
            (None, None) => 1.0,
        }
    }

    /// The gain of the splice fade-in that runs (1 when none does).
    fn shape(&self, t: u64, splice_len: u64) -> f32 {
        match self.fade_in {
            Some(f) => (elapsed(t, f, splice_len) * std::f64::consts::FRAC_PI_2).sin() as f32,
            None => 1.0,
        }
    }

    /// The gain the song plays at: its own gain times a splice fade-in, if one runs.
    fn gain(&self, t: u64, splice_len: u64) -> f32 {
        self.level(t) * self.shape(t, splice_len)
    }

    /// The run's shape over engine time `a .. b`: a splice fade-in, else unity.
    fn fade(&self, a: u64, b: u64, splice_len: u64) -> Fade {
        let progress = |t, f| elapsed(t, f, splice_len) as f32;
        self.fade_in.map_or(Fade::Unity, |f| Fade::EqualPowerIn { from: progress(a, f), to: progress(b, f) })
    }
}

/// Where a song plays: song position `pos` at engine time `t`, and on from there.
#[derive(Clone, Copy, Debug)]
struct Anchor {
    t: u64,
    pos: u64,
}

impl Anchor {
    fn pos(&self, t: u64) -> u64 {
        self.pos + t.saturating_sub(self.t)
    }

    /// Engine time at which song position `p` plays (already past: the anchor or earlier).
    fn time_of(&self, p: u64) -> u64 {
        if p >= self.pos { self.t + (p - self.pos) } else { self.t.saturating_sub(self.pos - p) }
    }
}

/// The song being played.
#[derive(Clone, Copy, Debug)]
struct Main {
    song: SongKey,
    /// Its key in the retired catalog, while it plays from there: it left the catalog, or the arrangement it plays was
    /// edited. `song` stays the key its audio has.
    retired: Option<SongKey>,
    /// The setlist item it was started from: (catalog setlist index, item index).
    item: Option<(usize, u32)>,
    /// The song position the item ends at (its `end_section`'s end, else the song's) and the song's own end, as they
    /// were when it started: a save applies from the next start (CORE-API 11, 2026-11-30).
    end: u64,
    song_end: u64,
    /// Engine time play took effect; a start that waits for its audio has it put off, block by block.
    play_t: u64,
    count_in: CountInParts,
    next_click: u32,
    anchor: Anchor,
    /// Stem audio has started (t >= the first stem sample).
    started: bool,
    /// Still in the count-in (before the start position's bar line).
    counting: bool,
    /// It waits for its audio (CORE-API 11, 2026-11-30): nothing of it has begun, its count-in neither.
    wait: Option<Wait>,
    /// Its own gain (a fade out, an unfade, a splice fade-in).
    gains: Gains,
    /// The transition it arrived in: its group buses rise (equal power) over `t0 .. t1`; the click and guide buses
    /// play from its start (CORE-API 11, 2026-11-30).
    transition: Option<TransIn>,
    /// The transition due was held (the next item's first second was not loaded): the item plays to its end and the
    /// next one starts as `auto_next` (CORE-API 11, 2026-11-30).
    held: bool,
    /// The arrangement it plays and the block that plays now (CORE-API 11, 2026-11-30 player phase 5); None plays
    /// the recording as it is. The block index only moves: the anchor stays the song position.
    arr: Option<(usize, usize)>,
}

impl Main {
    fn pos(&self, t: u64) -> u64 {
        self.anchor.pos(t)
    }

    fn time_of(&self, p: u64) -> u64 {
        self.anchor.time_of(p)
    }

    /// The song position the item ends at: its own end, or the song's once the playhead landed at or past that one (a
    /// jump, a seek). An arrangement ends with its last block instead.
    fn end(&self) -> u64 {
        if self.anchor.pos < self.end { self.end } else { self.song_end }
    }

    /// The block of the arrangement that plays (0 without one).
    fn block(&self) -> usize {
        self.arr.map_or(0, |(_, block)| block)
    }

    /// The song's own gain at engine time `t`.
    fn level(&self, t: u64) -> f32 {
        self.gains.level(t)
    }

    /// The gain the song plays at: its own gain times a splice fade-in, if one runs.
    fn gain(&self, t: u64, splice_len: u64) -> f32 {
        self.gains.gain(t, splice_len)
    }

    /// The transition's share of the group buses at engine time `t` (1 when none runs): equal power in.
    fn transition_gain(&self, t: u64) -> f32 {
        match self.transition {
            Some(tr) => tr.gain(t),
            None => 1.0,
        }
    }
}

/// A start that waits for its audio (CORE-API 11, 2026-11-30): the engine time it was due at, and the section and the
/// count-in it starts with, for a save while it waits.
#[derive(Clone, Copy, Debug)]
struct Wait {
    due: u64,
    section: Option<usize>,
    bars: u8,
}

/// A transition the incoming song arrived in: its group buses rise over `t0 .. t1` (equal power) for a crossfade and
/// play at full level for an overlap (CORE-API 11, 2026-11-30).
#[derive(Clone, Copy, Debug)]
struct TransIn {
    kind: Transition,
    t0: u64,
    t1: u64,
}

impl TransIn {
    /// Equal power in at engine time `t`, 0 at `t0` and 1 from `t1`.
    fn gain(&self, t: u64) -> f32 {
        if self.kind != Transition::Crossfade {
            return 1.0;
        }
        (elapsed(t, self.t0, self.t1.saturating_sub(self.t0)) * std::f64::consts::FRAC_PI_2).sin() as f32
    }
}

/// The old song of a running transition (CORE-API 11, 2026-11-30): it plays beside the main one, with its own anchor
/// and its own gain state, and its own shape ends it. It is not a `Tail` (a tail fades out over a few ms and the
/// oldest is evicted): it has its own slot and its own retired flag.
#[derive(Clone, Copy, Debug)]
struct Outgoing {
    song: SongKey,
    /// Its key in the retired catalog, as in `Main`.
    retired: Option<SongKey>,
    anchor: Anchor,
    gains: Gains,
    kind: Transition,
    /// Where its shape begins (the transition's start).
    t0: u64,
    /// Where its audio ends: the crossfade's end, or the outgoing item's end (an overlap ramps 5 ms from there).
    end: u64,
    /// The song position its audio runs out at, as in `Main`: a save never moves it (CORE-API 11, 2026-11-30).
    song_end: u64,
    /// The arrangement it plays and the block that plays now, as in `Main`.
    arr: Option<(usize, usize)>,
    /// The transition it had itself arrived in, when its song before ran out first: it is still rising.
    rise: Option<TransIn>,
}

impl Outgoing {
    /// The transition's share of its group buses at engine time `t`: equal power out for a crossfade, 1 (until its
    /// 5 ms ramp) for an overlap.
    fn transition_gain(&self, t: u64) -> f32 {
        let rise = self.rise.map_or(1.0, |tr| tr.gain(t));
        if self.kind == Transition::Overlap {
            return rise;
        }
        rise * (elapsed(t, self.t0, self.end.saturating_sub(self.t0)) * std::f64::consts::FRAC_PI_2).cos() as f32
    }

    /// The share of its click and guide buses at engine time `t`: they ramp to silence from the transition's start.
    fn click_share(&self, t: u64, ramp_len: u64) -> f32 {
        1.0 - elapsed(t, self.t0, ramp_len) as f32
    }
}

/// An unfade in progress (`transport.unfade`): back from the gain the fade reached to full (CORE-API 11, 2026-11-30).
#[derive(Clone, Copy, Debug)]
struct Unfade {
    t0: u64,
    len: u64,
    /// The gain the fade had reached.
    from: f32,
}

impl Unfade {
    /// The song's gain at engine time `t`: a raised cosine from `from` up to full, so it never steps nor overshoots.
    fn gain(&self, t: u64) -> f32 {
        let p = elapsed(t, self.t0, self.len);
        self.from + (1.0 - self.from) * ((1.0 - (p * std::f64::consts::PI).cos()) * 0.5) as f32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TailShape {
    SpliceOut,
    Ramp,
}

/// Whose gain a tail plays at: the old side of a splice is the same song, so it carries that song's own gain and the
/// transition's share while the song plays; once the song is let go it keeps the gain it had there.
#[derive(Clone, Copy, Debug, PartialEq)]
enum TailOf {
    Main,
    Outgoing,
    /// Let go (a stop ramp's own gain is in its progress): the level and the transition's share it keeps.
    Nothing { level: f32, share: f32 },
}

/// Audio fading out on its own: the old side of a splice, or a stop ramp.
#[derive(Clone, Copy, Debug)]
struct Tail {
    song: SongKey,
    retired: Option<SongKey>,
    of: TailOf,
    /// The click and guide buses' gain as a part of the group buses' (a let go tail: an outgoing song's fall silent
    /// 50 ms into its transition).
    click: f32,
    t0: u64,
    pos0: u64,
    /// Progress at t0 (0 unless the audio was itself fading in when the tail began).
    p0: f64,
    /// Frames of a whole fade (240 or 2400).
    total: u64,
    /// Frames this tail lasts: ceil((1 - p0) * total).
    len: u64,
    shape: TailShape,
    /// A stop: `Stopped` when it ends.
    stop: bool,
}

impl Tail {
    /// The old side of a splice at engine time `t`, song position `pos`, of a song that plays at `gains`: it starts
    /// where the audio is. If that was itself fading in at progress q (gain sin(q pi/2)), it starts at progress 1 - q
    /// (gain cos((1 - q) pi/2) = sin(q pi/2)), so the gain never jumps.
    fn splice(
        song: SongKey,
        retired: Option<SongKey>,
        of: TailOf,
        gains: &Gains,
        t: u64,
        pos: u64,
        total: u64,
    ) -> Tail {
        let p0 = gains.fade_in.map_or(0.0, |f| 1.0 - elapsed(t, f, total));
        Tail {
            song,
            retired,
            of,
            click: 1.0,
            t0: t,
            pos0: pos,
            p0,
            total,
            len: ((1.0 - p0) * total as f64).ceil() as u64,
            shape: TailShape::SpliceOut,
            stop: false,
        }
    }

    /// A linear ramp to silence at engine time `t`, song position `pos`, from the `gain` the song plays at: the
    /// part of a `total` frames ramp from full level that is left.
    fn ramp(song: SongKey, retired: Option<SongKey>, t: u64, pos: u64, gain: f64, total: u64) -> Tail {
        Tail {
            song,
            retired,
            of: TailOf::Nothing { level: 1.0, share: 1.0 },
            click: 1.0,
            t0: t,
            pos0: pos,
            p0: 1.0 - gain,
            total,
            len: (gain * total as f64).ceil() as u64,
            shape: TailShape::Ramp,
            stop: false,
        }
    }

    fn progress(&self, t: u64) -> f32 {
        (self.p0 + t.saturating_sub(self.t0) as f64 / self.total as f64).min(1.0) as f32
    }

    /// Its run over engine time `a .. b`, from block frame `frame`, at the song's own gain, its transition share and
    /// its click's part.
    fn run(&self, a: u64, b: u64, frame: u32, gain: TailGain) -> StemRun {
        let (from, to) = (self.progress(a), self.progress(b));
        let fade = match self.shape {
            TailShape::SpliceOut => Fade::EqualPowerOut { from, to },
            TailShape::Ramp => Fade::RampOut { from, to },
        };
        let len = (b - a) as u32;
        let click = match gain.click {
            (1.0, 1.0) => fade,
            (c0, c1) => {
                Fade::RampOut { from: 1.0 - fade.gain_at(0, len) * c0, to: 1.0 - fade.gain_at(len, len) * c1 }
            }
        };
        StemRun {
            song: self.song,
            frame,
            len,
            position: self.pos0 + (a - self.t0),
            fade,
            click,
            level: gain.level,
            transition: gain.share,
        }
    }
}

/// A tail's gains at the first and last frame of a run: its song's own level, the transition's share, and the click's
/// part.
struct TailGain {
    level: (f32, f32),
    share: (f32, f32),
    click: (f32, f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActKind {
    /// `transport.jump`: the song position to splice to when it names one (a block), the block it lands in, the
    /// section the queue shows, and the arrangement to play on from (the current catalog's, by index; CORE-API 11,
    /// 2026-11-30 player phase 5). The block and the section are that arrangement's own indexes, or the playing song's
    /// when there is none to play on from; `set_catalog` finds all of them again by id.
    Jump { pos: Option<u64>, block: Option<usize>, section: usize, adopt: Option<usize> },
    /// `transport.seek`: the song position to splice to, and the block it lands in (CORE-API 11, 2026-11-30 player
    /// phase 5).
    Seek { pos: u64, block: Option<usize> },
    Stop,
    /// `transport.go_next`: a crossfade to the next item at this line, over this many ms (CORE-API 11,
    /// 2026-11-30).
    GoNext { ms: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum At {
    /// At this engine time.
    Time(u64),
    /// When the song reaches this position.
    Pos(u64),
}

/// The queued jump or stop (the last accepted command wins).
#[derive(Clone, Copy, Debug)]
struct Act {
    kind: ActKind,
    at: At,
    /// The jump back a loop on a passed section queued: loop off before the splice cancels it (CORE-API 11).
    by_loop: bool,
    /// Its queue entry (id 0 for a seek and a loop's jump back, which the queue does not show).
    entry: Entry,
}

/// A queue entry's own id and who pressed it (CORE-API 11, 2026-11-30). Id 0 is never shown and never cancelled.
#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    id: u64,
    by: Option<ArrayString<BY_CAPACITY>>,
}

/// A queued action nothing pressed (a seek, a loop's jump back): it is not in the queue.
const NOT_SHOWN: Entry = Entry { id: 0, by: None };

/// What a spoken cue will say and when (CORE-API 11, 2026-11-30 player phase 5): the engine time of the landing, the
/// word the landed section speaks (a slot of `wl_core::cues::WORDS`), the song position of the last bar before the
/// landing, and the engine time of that bar's first beat.
#[derive(Clone, Copy, Debug)]
struct CueLanding {
    landing: u64,
    word: u8,
    bar: u64,
    first_beat: u64,
    /// The section it lands in, and whether that is the next item's (a `go_next`).
    section: usize,
    next: bool,
}

impl CueLanding {
    /// The same landing: a press that changes nothing about it, or a save that only moved the song or its words, leaves
    /// a running cue alone.
    fn same(&self, other: &CueLanding) -> bool {
        (self.landing, self.bar, self.first_beat, self.section, self.next)
            == (other.landing, other.bar, other.first_beat, other.section, other.next)
    }
}

/// The click on its own (CORE-API 11, 2026-11-30 player phase 3): a bar grid that goes on from the one a `click_on`
/// item ended on, or a fresh one when `transport.click` started it while stopped. Beat `i` plays at
/// `t0 + round(i * beat)` from the anchor, never accumulated; the accent is on beat 1 of a bar.
#[derive(Clone, Copy, Debug)]
struct Click {
    /// Engine time of the grid's first beat (`next` 0).
    t0: u64,
    /// The first beat still to come.
    next: u64,
    /// The bar and beat (1-based inside the bar) of that first beat: the song's next beat line's, or 1 / 1.
    first_bar: i32,
    first_beat: u32,
    bpm: f64,
    /// Beats to a bar.
    beats: u32,
}

impl Click {
    fn beat(&self) -> f64 {
        SAMPLE_RATE as f64 * 60.0 / self.bpm
    }

    /// Engine time of beat `i`.
    fn time_of(&self, i: u64) -> u64 {
        self.t0.saturating_add((i as f64 * self.beat()).round() as u64)
    }

    /// The bar and beat (1-based) of beat `i`: the counts go on from the first beat's.
    fn bar_beat(&self, i: u64) -> (i32, u32) {
        let beats = self.beats.max(1) as u64;
        let total = (self.first_beat.max(1) as u64 - 1).saturating_add(i);
        (self.first_bar.saturating_add((total / beats) as i32), (total % beats) as u32 + 1)
    }

    /// True when beat `i` is the first beat of a bar.
    fn accent(&self, i: u64) -> bool {
        self.bar_beat(i).1 == 1
    }

    /// The beat that most recently sounded at engine time `t` (the first one while it is still to come).
    fn index_at(&self, t: u64) -> u64 {
        if t <= self.t0 {
            return 0;
        }
        let mut i = ((t - self.t0) as f64 / self.beat()).floor() as u64;
        while i > 0 && self.time_of(i) > t {
            i -= 1;
        }
        while self.time_of(i + 1) <= t {
            i += 1;
        }
        i
    }

    /// The index of the first bar's beat 1 at or after engine time `t`: where a start or a stop waits.
    fn bar_line_at_or_after(&self, t: u64) -> u64 {
        let beats = self.beats.max(1) as u64;
        let mut i = (beats - (self.first_beat.max(1) as u64 - 1) % beats) % beats;
        if self.time_of(i) < t {
            let bar = (self.beat() * beats as f64).max(1.0);
            i += (((t - self.t0) as f64 / bar).floor().max(0.0) as u64).saturating_mul(beats);
        }
        while self.time_of(i) < t {
            i += beats;
        }
        i
    }

    /// Whole bars from engine time `t` until `at`, for the queue's `bars_left` (0 in the same bar).
    fn bars_until(&self, t: u64, at: u64) -> i32 {
        let now = self.bar_beat(self.index_at(t)).0;
        (self.bar_beat(self.index_at(at.max(t))).0 - now).max(0)
    }
}

/// A start the click waits for (CORE-API 11, 2026-11-30 player phase 3): `play` or `go_next` while the click runs
/// takes effect on its next bar line, where the click ends and the new song's count-in (or the song itself) begins.
#[derive(Clone, Copy, Debug)]
struct Launch {
    /// Engine time play takes effect: the click's next bar line.
    at: u64,
    armed: Armed,
    entry: Entry,
}

/// The next setlist item and its queue entry.
#[derive(Clone, Copy, Debug)]
struct NextItem {
    item: (usize, u32),
    entry: Entry,
}

/// A fade out in progress (`transport.stop {when: "fade"}`): its own length, the gain it starts from, and the one
/// queue entry it is (CORE-API 11, 2026-11-30).
#[derive(Clone, Copy, Debug)]
struct FadeRun {
    t0: u64,
    len: u64,
    /// 1, or the gain of an unfade the fade interrupted.
    from: f32,
    /// Its queue entry: the fade is one thing in the queue, with its own id and who pressed it.
    entry: Entry,
}

impl FadeRun {
    /// The song's gain at engine time `t`: a raised cosine from `from` to silence.
    fn gain(&self, t: u64) -> f32 {
        let p = elapsed(t, self.t0, self.len);
        self.from * ((1.0 + (p * std::f64::consts::PI).cos()) * 0.5) as f32
    }

    /// The frames still to run at engine time `t`.
    fn left(&self, t: u64) -> u64 {
        self.len.saturating_sub(t.saturating_sub(self.t0))
    }
}

/// A loop, a vamp or a `transport.repeat`: repeats `section` at its end.
#[derive(Clone, Copy, Debug)]
struct Repeat {
    section: usize,
    /// The block a repeat repeats when an arrangement plays (CORE-API 11, 2026-11-30 player phase 5).
    block: Option<usize>,
    /// A vamp: `on: false` exits at the section's end.
    vamp: bool,
    /// The section ends and play goes on: a vamp switched off, `once` with its passes played, `repeat off`.
    exiting: bool,
    /// `once`: the passes still to play before it goes on (1 = one more pass); `keep`: None.
    remaining: Option<u8>,
    /// The passes played since the repeat began: 1 in the first pass.
    passes: u32,
}

/// Events inside a block, in the order they are handled when they fall on the same sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Ev {
    TailEnd(usize),
    /// The outgoing song's own tail (a stop, or an overlap's 5 ms ramp) ended.
    TailEndOut,
    /// The outgoing song's audio ended: a crossfade reached silence, an overlap ramps out over 5 ms.
    OutEnd,
    /// The outgoing song's splice fade-in ended.
    OutFadeInEnd,
    /// The block the outgoing song plays reached its end, and another one follows it.
    OutBlockEnd,
    FadeInEnd,
    /// `transport.stop {when: "fade"}` reached silence: stop as after `stop now`.
    FadeOutEnd,
    /// `transport.unfade` reached full: the song plays on.
    UnfadeEnd,
    /// A start has waited its 3 s for its audio: it begins without it (CORE-API 11, 2026-11-30).
    StartLate,
    StemsStart,
    Downbeat,
    /// A start the click waited for reached its bar line (CORE-API 11, 2026-11-30 player phase 3).
    Launch,
    Act,
    Repeat,
    VampExit,
    /// The block that plays reached its end (CORE-API 11, 2026-11-30 player phase 5): after `Act` and `Repeat`,
    /// which own the same sample, and after a vamp leaving, which lets play go on.
    BlockEnd,
    SongEnd,
}

/// What `transport.play` starts: a song, its setlist item, its start section and its count-in bars.
type Armed = (SongKey, Option<(usize, u32)>, Option<usize>, u8);

/// The transition a playing item calls for, due at engine time `at` (CORE-API 11, 2026-11-30): the item that starts,
/// the song and position it starts at, the kind and its length. The audio thread asks for it in the block it starts
/// in, checks its page pool for the item's first second and answers `decide_transition`; the control thread's mirror
/// takes the same answer at the same sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransitionDue {
    /// Engine time the incoming song starts (and the outgoing song's fade begins).
    pub at: u64,
    /// The transition's own end: the end of the crossfade (`at` plus its length).
    pub end: u64,
    /// The setlist item that starts: (catalog setlist index, item index).
    pub item: (usize, u32),
    /// The song it plays.
    pub song: SongKey,
    /// The song position it starts at.
    pub start: u64,
    /// The transition's length in ms, 500..15000.
    pub ms: u32,
    pub kind: Transition,
}

/// A start the audio thread answers from its page pool (CORE-API 11, 2026-11-30): the song and the position it plays
/// from. Once its first second is loaded it answers `decide_start`; the control thread's mirror takes the same answer
/// at the same sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartDue {
    pub song: SongKey,
    /// The song position it starts at.
    pub start: u64,
}

/// The longest a start waits for its audio (CORE-API 11, 2026-11-30), in engine samples: 3 s.
const START_WAIT: u64 = 3 * SAMPLE_RATE as u64;
/// Most events handled at one sample (a guard; real songs need a handful).
const MAX_STEPS: u32 = 64;
/// Most beats one block of a cue bar looks at (a bar holds at most 16; a guard).
const MAX_CUE_BEATS: u32 = 24;

/// The transport state machine. Rules it implements (CORE-API 5.2, SONG-PACKAGE 4-5):
/// - play: the current setlist item, or the song set by `cue`, from `from_section` / the item's `start_section` /
///   0, after its count-in (`Timeline::count_in`); `busy` while playing.
/// - a start (a play, one from the running click, an `auto_next`; CORE-API 11, 2026-11-30) begins once the audio thread
///   has answered that its first second is loaded (`start_due` / `decide_start`), its count-in with it, and 3 s after it
///   was due at the latest, which `StartLate` reports. Until then it is the playing song, at its start position, and
///   nothing of it has begun: every form of `stop` ends it, `play` replaces it (by the row chosen meanwhile, if one was),
///   the rest is as in a count-in. A save finds its song, row and section again by id and starts them as they are then;
///   when one is gone the start is dropped, which is a stop (`Stopped`).
/// - cue: stopped only (else `busy`); sets what play starts.
/// - stop `now` ramps out over 50 ms at once; `bar` / `section_end` start that ramp at that line.
/// - stop `fade` (CORE-API 11, 2026-11-27 wave 2, 2026-11-30): playing only (else `not_playing`); every stem of the
///   song, click and guide included, fades from its level to silence over its own `fade_ms` (500..15000, else
///   `out_of_range`; absent = the show's `player.fade_ms`, the 3 s default when nothing filled one in). It is a raised
///   cosine and then the transport stops as after `stop now`. Live channels and the effects are untouched. While it
///   fades `pending` is `fade_out` with the `ms_left` still to run, and every other transport command but `stop now`
///   and `transport.unfade` is `busy` (a `fade_ms` on another `when` is `bad_message`); `stop now` ends the fade at
///   once with its 50 ms ramp from the level reached.
/// - `transport.unfade` (CORE-API 11, 2026-11-30): while the tracks fade out (else `not_playing`) they come back from
///   the gain the fade reached to full over 500 ms along a raised cosine, then the song plays on and nothing is
///   queued. The gain belongs to the song: a fade started during an unfade goes on from the gain it reached, a jump
///   or a repeat splices without a step, and a stop during an unfade ramps from the gain reached.
/// - jump and loop: playing only (else `not_playing`); the splice happens at the next bar (or beat) line at or after
///   `now`, and a command less than one engine block before the line takes the following line; `now` splices at
///   once. At the splice every stem crossfades over 5 ms (equal power) to the target section's start; a section
///   start off the grid is landed on exactly. A loop is a jump to its own start at its `end_sample`, exactly; a loop
///   on a section the playhead has passed (its end at or before it) first jumps back to its start at the next bar,
///   as jump `at: bar`; loop off before that splice cancels it (CORE-API 11, 2026-11-27). vamp repeats the current
///   section; `on: false` exits at its end.
/// - seek: playing only (else `not_playing`); the playhead moves to `position` (clamped to the song) at once with
///   the jump splice; it cancels a queued jump, stop or loop-back, and a loop or vamp ends unless `position` is
///   inside the repeated section (CORE-API 11, 2026-11-27).
/// - setlist select / next / prev while playing set only the NEXT item; never cut the song. `select` names the item by
///   `index` or by `item_id`, exactly one of the two. `transition: auto_next` starts the next item when this one ends.
///   A new catalog finds the playing, ready and next items again by item id (CORE-API 11, 2026-11-30).
/// - jump `at: section_end` (CORE-API 11, 2026-11-30): the end of the section that plays; in no section the next
///   section's start, else the song's end. It ends the repeat that runs on that section.
/// - repeat (CORE-API 11, 2026-11-30): playing only (else `not_playing`); `keep` repeats the section (default: the
///   one that plays) until off, `once` plays it exactly twice from its start and goes on, `off` lets it end and goes
///   on whatever started it (a loop, a vamp or a repeat). A section the playhead has passed first jumps back to its
///   start at the next bar, as a loop does. `loop` and `vamp` stay as they are and show as `keep`.
/// - cancel (CORE-API 11, 2026-11-30): drops the queued jump, stop or next item with that `queue_id`; a fade out is
///   `busy` (as every command is while it runs) and an entry that already happened or is unknown is `not_found`,
///   which never starts anything.
/// - transitions (CORE-API 11, 2026-11-30): a row whose `transition` is `crossfade` or `overlap` starts the next item
///   `transition_ms` before the item's end (`end_section`'s end when it names one, else the song's end), moved earlier
///   to the outgoing song's bar line at or before that point, never before the item's first bar and never in the past.
///   `transition_due` names it; the audio thread answers `decide_transition` from its page pool. The old song plays on
///   as the outgoing one (its own anchor and gain, its own slot, not a `Tail`) and the new one starts as the main one
///   with no count-in. `crossfade` fades every group of both songs over the transition (equal power); `overlap` plays
///   both at full level to the outgoing item's end and then ramps it out over 5 ms. The outgoing song's click and
///   guide ramp to silence over 50 ms from the transition's start; the incoming one's play from its start. A last
///   item, or a next item whose song the catalog does not have, stops as `transition: stop` does; a held one plays to
///   its end and then starts the next item as `auto_next`. The outgoing song finishes its own shape, also when the
///   incoming item ends under it; a new transition starts only when no outgoing song is left (2026-12-01). A stop
///   queued for a line wins over the transition, and an act that can no longer happen leaves the queue when the
///   transition starts. No transition starts, and no next item, while the tracks fade out (the end reached in a fade is
///   a stop) or while a repeat holds the song (2026-11-30).
///   A transition whose point has passed when it is let go (or a jump or a seek landed behind it: our reading) starts at
///   the next bar line, shortened to end with the item; with none left 5 ms or more before that end the next item follows
///   it, as `auto_next` (2026-11-30).
/// - what a playing item is (its end, its arrangement) is taken when it starts: a save applies from its next start. An
///   end the playhead landed past no longer ends the song, which plays on to its own end; a landing before it counts
///   again (our reading; CORE-API 11, 2026-11-30). A re-import never moves the song's own end either, of the playing nor
///   the outgoing song: a jump, a seek, a loop or a repeat past it is `not_found` until the song starts again, a pass of a
///   repeat ends there at the latest, and a queued jump whose block or section is gone (or past it) is dropped. An item
///   that ends before its audio does ramps out over 5 ms (our reading).
/// - `transport.go_next` (CORE-API 11, 2026-11-30): playing only (else `not_playing`), `busy` while a transition runs
///   and in a block where one is due, `not_found` without a next item; a crossfade to the next item at the next bar
///   line (the item's end when that comes first), over `fade_ms` (500..15000, else `out_of_range`; absent = the show's
///   `player.fade_ms`). It is one queue entry (`go_next`) and can be cancelled. It goes through the same page-pool
///   decision as an auto transition (`transition_due` / `decide_transition`, 2026-12-01): answered `!go` it starts nothing, its entry stays for the
///   next bar line, and past the item's end the item plays to its end and starts the next one as `auto_next`.
/// - `transport.click` (CORE-API 11, 2026-11-30 player phase 3): the click on its own. `on: true` starts it when the
///   transport is stopped (its first click at once, accented, bar 1 beat 1) with `bpm` (20..300, default 120) and
///   `beats` (2..12, default 4) and answers `busy` while a song plays, or it changes the tempo and bar length of the
///   click that runs, from its next beat; `on: false` stops it, and so does every form of `transport.stop` (`bar` and
///   `section_end` end it on its next bar line, `now` and `fade` at once). While only the click runs its hits go to the
///   count-in's buffer (the `click` source: ears only) and the state is `click`. A `click_on` item ends into it on the
///   grid the song left: the first hit is on the next beat line of the song's last tempo and time signature (on it when
///   the song ended exactly on one), and the bar and beat counts go on. `play` and `go_next` there queue their start
///   for the click's next bar line, where the click ends and the song's count-in (or the song, when it has none)
///   begins: the queue shows that start as `next_item` with `bars_left`, `transport.cancel` drops it and the click
///   plays on.
/// - `not_found` for an unknown song, section, block or setlist id or an index past the end.
///
/// Arrangements (CORE-API 11, 2026-11-30 player phase 5): an item whose row names one plays the song's blocks in
/// order, and `Main::arr` says which. The song position stays the song's: a block that follows the one before without a
/// gap plays on (only the block index moves), any other is spliced on the line with the 5 ms crossfade, and after the
/// last block the item ends (`Ev::BlockEnd`, after `Act` and `Repeat`, which own the same sample). `arr_position` and
/// `from_arr` map between the song and arrangement time; the item ends where its last block does, `bars_left` counts
/// each block's bars on the song's own grid, a section end is the end of the block that plays, a repeat repeats the
/// block, a jump names a block (or a section, which plays its next block, else the nearest earlier one) and a seek
/// takes an arrangement position. A line past the block's end is the next bar (or beat) of arrangement time, and the
/// outgoing song of a transition plays its blocks on, spliced as the main one's. Our readings: a splice whose two sides
/// meet at the same sample still fades (both sides at the same position, so the audio is continuous either way); the
/// transition's start is so many arrangement samples before the item's end; and a jump reads the current catalog's
/// arrangement, so it lands in the one the desk shows. `set_catalog` keeps the arrangement a playing item started with
/// (retired) until the song stops or a jump moves it onto the current one; an outgoing song whose arrangement went with
/// another retired catalog plays the recording on.
///
/// Every queue entry carries its own id (the machine's counter `next_id`, which only grows: a mirror fed the same
/// commands makes the same ids) and the name of whoever pressed it. `info()` shows them in the order they will
/// happen; a seek and a loop's jump back are the machine's own and are not in it.
///
/// Our readings: a transition the audio thread answered `go` for starts even when its outgoing song has already
/// reached its own end (nothing is left to fade, so only the incoming song rises); a `transition_ms` outside
/// 500..15000 refuses the row at `play` (`out_of_range`) and never runs; the count-in is not "playing" (jump / loop /
/// vamp answer `not_playing`, stop acts at once); the
/// one-block rule also applies to stop `bar`; a line past the song's end (or past a looping section's end) acts
/// there; a jump to another section ends a loop or vamp; a song set by `cue` plays without a count-in; stop while
/// stopped is accepted and only cuts an outgoing song that still sounds; when a song stops or ends, a queued next item
/// becomes the current one, and a song that ends by itself moves the setlist on to the following item; `SongStart` marks the first stem sample,
/// which is under the count-in when the song has a pickup; the next item's `bars_left` counts to the song's end and
/// is null without sections; a jump `at: section_end` from the song's last section acts on the song's own last sample
/// (the jump comes before the song's end does), so the song plays on from the section it jumped to; a fade or an
/// unfade that starts inside a 5 ms splice fade-in drops the rest of that fade-in, and the song's own gain is sampled
/// at each block's ends and interpolated across it.
#[derive(Clone, Debug)]
pub struct TransportMachine {
    catalog: Arc<Catalog>,
    /// The catalog a playing song came from after a new catalog dropped it; released in `apply` / `set_catalog`.
    retired: Option<Arc<Catalog>>,
    /// A catalog nothing plays from any more, for the caller to drop off the audio thread (`take_released`).
    released: Option<Arc<Catalog>>,
    block: u64,
    splice_len: u64,
    ramp_len: u64,
    /// The 500 ms of `transport.unfade` (CORE-API 11, 2026-11-30); a fade's own length rides in its `FadeRun`.
    unfade_len: u64,
    /// The loaded setlist and its current item: (catalog setlist index, item index).
    sel: Option<(usize, u32)>,
    /// The item to play next, set while playing.
    next: Option<NextItem>,
    /// The song set by `transport.cue` and its start section.
    cued: Option<(SongKey, Option<usize>)>,
    main: Option<Main>,
    /// The old song of a running transition: its own slot, not a `Tail` (CORE-API 11, 2026-11-30).
    outgoing: Option<Outgoing>,
    /// The outgoing song's own short tail (a stop, or an overlap's 5 ms ramp): its own slot, so it never evicts a
    /// splice's tail.
    out_tail: Option<Tail>,
    tails: ArrayVec<Tail, 4>,
    pending: Option<Act>,
    repeat: Option<Repeat>,
    /// The next queue id: it only grows (CORE-API 11, 2026-11-30).
    next_id: u64,
    by: Option<ArrayString<BY_CAPACITY>>,
    /// The end of the last rendered block (or the last command's time).
    last_t: u64,
    /// The click on its own, after a `click_on` item or `transport.click`; nothing else plays then (CORE-API 11,
    /// 2026-11-30 player phase 3).
    click: Option<Click>,
    /// The start waiting for the click's next bar line (`play` or `go_next` while the click runs).
    launch: Option<Launch>,
    /// A save dropped the start that waited for its audio: `Stopped` in the next block (CORE-API 11, 2026-11-30).
    dropped: bool,
    /// The start whose audio the audio thread has answered is loaded, for the block it answered in (CORE-API 11,
    /// 2026-11-30).
    go: Option<StartDue>,
    /// The pack's words by song and section, swapped in off the audio thread (CORE-API 11, 2026-11-30 player phase 5);
    /// None while cues are off or the pack is missing.
    cue_words: Option<Arc<CueWordTable>>,
    /// A cue the machine ended before its landing, after its words had begun: the engine time the guide's way back
    /// starts, and the gain it was at (CORE-API 11, 2026-11-30 player phase 5).
    cue_return: Option<(u64, f32)>,
    /// The landing whose 5 ms splice fade back runs on past the block the cue's act landed in, so the guide never
    /// steps up at a block line (CORE-API 11, 2026-11-30 player phase 5).
    cue_splice: Option<u64>,
    /// The cue of the accepted landing, as of the last block, while it is whole: its bar had not begun when it was
    /// accepted. Any other says nothing.
    cue: Option<CueLanding>,
    /// The cue's duck at a bar's first beat, in samples.
    cue_duck: u64,
    /// The words' way back and a cancel's fade, in samples.
    cue_back: u64,
}

impl TransportMachine {
    /// A stopped machine. `block_frames` is the engine block (128).
    pub fn new(catalog: Arc<Catalog>, block_frames: u32) -> Self {
        TransportMachine {
            catalog,
            retired: None,
            released: None,
            block: block_frames.max(1) as u64,
            splice_len: ms_to_samples(SPLICE_FADE_MS as f64).max(1),
            ramp_len: ms_to_samples(STOP_RAMP_MS as f64).max(1),
            unfade_len: ms_to_samples(UNFADE_MS as f64).max(1),
            sel: None,
            next: None,
            cued: None,
            main: None,
            outgoing: None,
            out_tail: None,
            tails: ArrayVec::new(),
            pending: None,
            repeat: None,
            next_id: 0,
            by: None,
            last_t: 0,
            click: None,
            launch: None,
            dropped: false,
            go: None,
            cue_words: None,
            cue_return: None,
            cue_splice: None,
            cue: None,
            cue_duck: ms_to_samples(CUE_DUCK_MS as f64).max(1),
            cue_back: ms_to_samples(CUE_BACK_MS as f64).max(1),
        }
    }

    fn song_in(&self, key: SongKey, retired: Option<SongKey>) -> Option<&CatalogSong> {
        let song = match retired {
            Some(own) => self.retired.as_ref()?.song(own),
            None => self.catalog.song(key),
        };
        song.map(|s| &**s)
    }

    fn main_song(&self) -> Option<&CatalogSong> {
        self.main.as_ref().and_then(|m| self.song_in(m.song, m.retired))
    }

    fn setlist_at(&self, index: usize) -> Option<&Setlist> {
        self.catalog.setlists.get(index).map(|s| &**s)
    }

    /// The row of a setlist item (catalog setlist index, item index).
    fn row(&self, item: (usize, u32)) -> Option<&SetlistItem> {
        self.catalog.row(item)
    }

    /// The song a setlist item plays, when the catalog has it.
    fn item_song(&self, item: (usize, u32)) -> Option<SongKey> {
        self.catalog.song_key(&self.row(item)?.song_id)
    }

    /// The machine's catalog: the control thread takes it from the snapshot it rebuilds its mirror from (CORE-API 11,
    /// 2026-12-01).
    pub fn catalog(&self) -> &Arc<Catalog> {
        &self.catalog
    }

    /// The end of the last block this machine rendered: where a snapshot stands (CORE-API 11, 2026-12-01).
    pub fn at(&self) -> u64 {
        self.last_t
    }

    /// The songs audio comes from, each as often as it does: the one that plays (its count-in included), the outgoing one
    /// of a transition, also when nothing else plays, and the ramps and splices that run out (CORE-API 11, 2026-11-30).
    pub fn sounding(&self) -> impl Iterator<Item = &SongId> {
        self.songs_with(self.main)
    }

    /// Those of them that have begun, so not a start that waits for its audio (CORE-API 11, 2026-11-30).
    pub fn begun(&self) -> impl Iterator<Item = &SongId> {
        self.songs_with(self.main.filter(|m| m.wait.is_none()))
    }

    fn songs_with(&self, main: Option<Main>) -> impl Iterator<Item = &SongId> {
        let main = main.map(|m| (m.song, m.retired));
        let outgoing = self.outgoing.map(|o| (o.song, o.retired));
        let tails = self.tails.iter().chain(&self.out_tail).map(|t| (t.song, t.retired));
        let songs = main.into_iter().chain(outgoing).chain(tails);
        songs.filter_map(|(key, retired)| Some(&self.song_in(key, retired)?.song.id))
    }

    /// The song of a start that waits for its audio: `sounding` names it too, but nothing of it has (CORE-API 11,
    /// 2026-11-30).
    pub fn waiting(&self) -> Option<&SongId> {
        let m = self.main.filter(|m| m.wait.is_some())?;
        Some(&self.song_in(m.song, None)?.song.id)
    }

    /// The song of a start that is still to sound and the position it plays from: it waits for its audio or for the
    /// click's bar line, or its count-in runs (CORE-API 11, 2026-11-30).
    pub fn start_ahead(&self) -> Option<(&SongId, u64)> {
        let (song, start) = match (self.main, self.launch) {
            (Some(m), _) if !m.started => (self.song_in(m.song, m.retired)?, m.anchor.pos),
            (None, Some(Launch { armed: (key, item, section, _), .. })) => {
                (self.song_in(key, None)?, self.start_at(key, item, section))
            }
            _ => return None,
        };
        Some((&song.song.id, start))
    }

    /// Replaces the catalog at a block boundary. The current and next song are found again by id; if the playing
    /// song is gone it keeps playing from the old catalog entry until it ends (playback never stops by itself).
    pub fn set_catalog(&mut self, catalog: Arc<Catalog>) {
        let old = std::mem::replace(&mut self.catalog, catalog);
        self.move_start(&old);
        let old_retired = self.retired.take();
        let source = |retired: Option<SongKey>| if retired.is_some() { old_retired.as_ref() } else { Some(&old) };
        // A song held by the machine, found again in the new catalog by id: (key, retired, old entry). The arrangement a
        // playing item started with is kept as it was until the song stops or moves on (CORE-API 11, 2026-11-30 player
        // phase 5): an edit of it plays from the next start, so the song plays on from its old entry.
        type Place = (SongKey, Option<SongKey>, Arc<CatalogSong>);
        let relocate = |key: SongKey, retired: Option<SongKey>, arr: Option<(usize, usize)>| -> Option<Place> {
            let own = retired.unwrap_or(key);
            let entry = source(retired)?.song(own)?.clone();
            let Some(key) = self.catalog.song_key(&entry.song.id) else { return Some((key, Some(own), entry)) };
            let edited = arr.is_some_and(|(arr, _)| {
                self.catalog.song(key).is_none_or(|s| s.arrangements.get(arr) != entry.arrangements.get(arr))
            });
            Some((key, edited.then_some(own), entry))
        };
        let section_in = |entry: &CatalogSong, index: usize, new: Option<&CatalogSong>| -> Option<usize> {
            let id = &entry.song.sections.get(index)?.id;
            new.unwrap_or(entry).timeline.section_index(id)
        };

        let mut keep_retired: Option<Arc<Catalog>> = None;
        // The playing item was deleted with its row: (the old setlist index, its old item index).
        let mut deleted: Option<(usize, u32)> = None;
        if let Some(mut m) = self.main.filter(|m| m.wait.is_none()) {
            match relocate(m.song, m.retired, m.arr) {
                Some((key, gone, entry)) => {
                    let new_entry = if gone.is_some() { None } else { self.catalog.song(key).cloned() };
                    if gone.is_some() {
                        keep_retired = source(m.retired).cloned();
                    }
                    let new_ref = new_entry.as_deref();
                    // A queued jump is found again by the ids of its block or its section; when that is gone, or moved
                    // past the end that plays, the jump is dropped (CORE-API 11, 2026-11-30).
                    self.pending = self.pending.and_then(|act| {
                        let kind = match act.kind {
                            ActKind::Jump { block: Some(block), adopt: Some(adopt), .. } => {
                                let id = &old.song(m.song)?.arrangements.get(adopt)?.blocks().get(block)?.id;
                                let current = self.catalog.song(key).map(|s| &**s);
                                let (index, arr, fresh) = jump_arr(current, &entry, m.arr?.0, m.song_end)?;
                                jump_to_block(index, arr, fresh, arr.block_index(id)?)
                            }
                            // A block of the arrangement that plays, which a save never changes.
                            ActKind::Jump { block: Some(_), .. } => act.kind,
                            ActKind::Jump { section, .. } => {
                                let section = section_in(&entry, section, new_ref)?;
                                let start = new_ref.unwrap_or(&entry).timeline.sections().get(section)?.start_sample;
                                if start >= m.song_end {
                                    return None;
                                }
                                ActKind::Jump { pos: None, block: None, section, adopt: None }
                            }
                            ActKind::Seek { .. } | ActKind::Stop | ActKind::GoNext { .. } => act.kind,
                        };
                        Some(Act { kind, ..act })
                    });
                    self.repeat = self
                        .repeat
                        .and_then(|r| section_in(&entry, r.section, new_ref).map(|s| Repeat { section: s, ..r }));
                    m.song = key;
                    m.retired = gone;
                    // The item is found again by its id, wherever its row moved: playback goes on with the same row's
                    // song, next item and transition (CORE-API 11, 2026-11-30).
                    if let Some((s, i)) = m.item {
                        m.item = remap_item(&old, &self.catalog, s, i);
                        if m.item.is_none() {
                            deleted = Some((s, i));
                        }
                    }
                    self.main = Some(m);
                }
                None => {
                    self.main = None;
                    self.outgoing = None;
                    self.out_tail = None;
                    self.pending = None;
                    self.repeat = None;
                }
            }
        }
        // The outgoing song of a transition and the tails are found again by id too, and play on from the retired
        // catalog when the new one dropped them or edited the outgoing arrangement (CORE-API 11, 2026-11-30). Only one
        // retired catalog is kept: a song of another one is let go, an arrangement of another one plays its recording on.
        let mut keep = |key: SongKey, retired: Option<SongKey>, arr| -> Option<(SongKey, Option<SongKey>)> {
            let (key, gone, _) = relocate(key, retired, arr)?;
            if gone.is_some() {
                let from = source(retired)?;
                if !Arc::ptr_eq(keep_retired.get_or_insert_with(|| from.clone()), from) {
                    return None;
                }
            }
            Some((key, gone))
        };
        self.outgoing = self.outgoing.and_then(|o| {
            [o.arr, None].into_iter().find_map(|arr| {
                keep(o.song, o.retired, arr).map(|(song, retired)| Outgoing { song, retired, arr, ..o })
            })
        });
        self.tails = self
            .tails
            .iter()
            .filter_map(|t| keep(t.song, t.retired, None).map(|(song, retired)| Tail { song, retired, ..*t }))
            .collect();
        self.out_tail = self
            .out_tail
            .and_then(|t| keep(t.song, t.retired, None).map(|(song, retired)| Tail { song, retired, ..t }));
        self.cued = self.cued.and_then(|(key, section)| {
            let entry = old.song(key)?;
            let new_key = self.catalog.song_key(&entry.song.id)?;
            let new_entry = self.catalog.song(new_key)?;
            match section {
                None => Some((new_key, None)),
                Some(s) => section_in(entry, s, Some(new_entry)).map(|s| (new_key, Some(s))),
            }
        });
        self.sel = self.sel.and_then(|(s, i)| {
            remap_item(&old, &self.catalog, s, i).or_else(|| deleted_survivor(&old, &self.catalog, s, i))
        });
        // The start the click waits for is found again by id too; when its song, its item or its section is gone it is
        // dropped and the click plays on (CORE-API 11, 2026-11-30 player phase 3).
        self.launch =
            self.launch.and_then(|l| Some(Launch { armed: move_armed(&old, &self.catalog, l.armed)?, ..l }));
        self.next = self
            .next
            .and_then(|n| remap_item(&old, &self.catalog, n.item.0, n.item.1).map(|item| NextItem { item, ..n }));
        if self.next.is_none() {
            // A deleted playing row: the first later row of the old list that still exists is the next item, and the
            // song end only makes it current (it waits for play, as a `stop` row would).
            if let Some(item) = deleted.and_then(|(s, i)| later_survivor(&old, &self.catalog, s, i)) {
                self.next_id += 1;
                self.next = Some(NextItem { item, entry: Entry { id: self.next_id, by: None } });
            }
        }
        self.retired = keep_retired;
        if let Some(r) = old_retired {
            let kept = self.retired.as_ref().is_some_and(|k| Arc::ptr_eq(k, &r));
            if !kept {
                self.release(r);
            }
        }
        // `old` drops here; the caller still holds the catalog it replaced (wl-audio sends that to its trash).
    }

    /// A start that waits for its audio has not begun, so it starts what the new catalog has (CORE-API 11, 2026-11-30):
    /// its song, its row and its section found again by id, due when it was; one of them gone, it is dropped.
    fn move_start(&mut self, old: &Catalog) {
        let Some(m) = self.main else { return };
        let Some(w) = m.wait else { return };
        let Some((key, item, section, bars)) = move_armed(old, &self.catalog, (m.song, m.item, w.section, w.bars))
        else {
            return self.drop_start();
        };
        // A stop accepted in this block stands.
        let pending = self.pending;
        self.start_main(m.play_t, key, item, self.start_at(key, item, section), bars);
        self.pending = pending;
        if let Some(m) = self.main.as_mut() {
            m.wait = Some(Wait { due: w.due, section, bars });
        }
    }

    /// Drops a start that waits for its audio: a stop.
    fn drop_start(&mut self) {
        self.main = None;
        self.dropped = true;
        self.clear_play();
    }

    /// Drops a start that waits for a song the catalog has only for what sounds, those from index `own` on: the save
    /// deleted it (CORE-API 11, 2026-11-30).
    pub fn drop_start_from(&mut self, own: usize) {
        if self.main.is_some_and(|m| m.wait.is_some() && m.song.0 as usize >= own) {
            self.drop_start();
        }
    }

    /// The catalog this machine let go of (a retired one nothing plays from any more), if any: drop it off the
    /// audio thread. Until it is taken, a further retired catalog stays held rather than being freed here.
    pub fn take_released(&mut self) -> Option<Arc<Catalog>> {
        self.released.take()
    }

    /// Parks a catalog for `take_released`; only when that slot is full is it dropped here (our reading: the
    /// caller takes it after every `apply` and `set_catalog`).
    fn release(&mut self, catalog: Arc<Catalog>) {
        if self.released.is_none() {
            self.released = Some(catalog);
        } else {
            drop(catalog);
        }
    }

    /// Swaps the pack's words in, off the audio thread (CORE-API 11, 2026-11-30 player phase 5); None turns cues off.
    /// Answers the table it replaced, for the caller to drop elsewhere.
    pub fn set_cue_words(&mut self, words: Option<Arc<CueWordTable>>) -> Option<Arc<CueWordTable>> {
        std::mem::replace(&mut self.cue_words, words)
    }

    /// The spoken cue an accepted jump, a go_next or a keep / once repeat will make, as of engine time `t`: its word,
    /// the landing and the last bar before it (CORE-API 11, 2026-11-30 player phase 5). None when nothing is accepted,
    /// its word is missing, or the landing has no whole bar before it.
    fn cue_landing(&self, t: u64) -> Option<CueLanding> {
        let words = self.cue_words.as_deref()?;
        let m = self.main?;
        let (landing, song, section, next) = self.cue_target(&m, t)?;
        let word = words.word(song, section);
        if word == NO_WORD {
            return None;
        }
        let tl = &self.song_in(m.song, m.retired)?.timeline;
        let pos = m.pos(landing);
        let bar = tl.line_at_or_before(pos.checked_sub(1)?, Grid::Bar)?;
        if bar >= pos {
            return None;
        }
        Some(CueLanding { landing, word, bar, first_beat: m.time_of(bar), section, next })
    }

    /// Where a spoken cue lands: its engine time, the song of the landed section, that section, and whether the song is
    /// the next item's (CORE-API 11, 2026-11-30 player phase 5). A seek and a stop say nothing.
    fn cue_target(&self, m: &Main, t: u64) -> Option<(u64, SongKey, usize, bool)> {
        if let Some(act) = self.pending {
            let landing = self.act_time(m, &act, t)?;
            return match act.kind {
                ActKind::Jump { section, adopt, .. } => {
                    let song = self.jump_song(m, adopt)?;
                    (section < song.timeline.sections().len()).then_some((landing, m.song, section, false))
                }
                ActKind::GoNext { .. } => {
                    let item = self.next_item_after(*m)?;
                    let key = self.item_song(item)?;
                    let start = self.item_start(item)?;
                    let section = self.song_in(key, None)?.timeline.section_at(start)?;
                    Some((landing, key, section, true))
                }
                ActKind::Seek { .. } | ActKind::Stop => None,
            };
        }
        // A repeat switched on speaks on its first way back only (CORE-API 11, 2026-11-30 player phase 5): a vamp
        // never lands, a second pass has said the word already.
        let r = self.repeat.filter(|r| !r.vamp && !r.exiting && r.passes == 1)?;
        let (_, end) = self.repeat_span(m, r.section, r.block)?;
        Some((m.time_of(end), m.song, r.section, false))
    }

    /// The engine time a queued act lands at, as `next_event` maps it: a song position follows the anchor, and a
    /// running repeat's end cuts it short (CORE-API 11, 2026-11-30 player phase 5).
    fn act_time(&self, m: &Main, act: &Act, t: u64) -> Option<u64> {
        match act.at {
            At::Time(x) => Some(x),
            At::Pos(p) => Some(m.time_of(self.act_pos(m, p, m.pos(t)))),
        }
    }

    /// The song position an act queued for position `p` happens at, the playhead at `pos`: the pass's end cuts it short
    /// under a running repeat, and the end of the item (of the block that plays, in an arrangement) always does.
    fn act_pos(&self, m: &Main, p: u64, pos: u64) -> u64 {
        let pass_end = self.repeat_end(m, pos).filter(|(r, _)| !r.exiting).map_or(u64::MAX, |(_, end)| end);
        p.min(pass_end).min(self.block_of(m).map_or(m.end(), |b| b.end))
    }

    /// The song position a queued act shows, the playhead at `pos`.
    fn act_sample(&self, m: &Main, at: At, pos: u64) -> u64 {
        match at {
            At::Time(x) => m.pos(x),
            At::Pos(p) => self.act_pos(m, p, pos),
        }
    }

    /// The repeat that runs and the song position its pass ends at, while that is still ahead of the playhead `pos`.
    fn repeat_end(&self, m: &Main, pos: u64) -> Option<(Repeat, u64)> {
        let r = self.repeat?;
        let (start, end) = self.repeat_span(m, r.section, r.block)?;
        (end > start && end >= pos).then_some((r, end))
    }

    /// The cue to say from engine time `now`, a block's start (CORE-API 11, 2026-11-30 player phase 5). A landing less
    /// than one whole bar away says nothing: the bar before it had begun when it was accepted. A cue dropped or replaced
    /// since the last block ends: its words fade in 50 ms and the guide comes back with them, when its bar had begun.
    fn take_cue(&mut self, now: u64) -> Option<CueLanding> {
        let last = self.cue;
        let goes_on = |cue: &CueLanding| last.is_some_and(|last| last.same(cue));
        // A `go_next` that lands in this block has started already (its decision comes before the block is rendered).
        let landed = last.filter(|cue| cue.next && cue.landing >= now)
            .filter(|cue| self.outgoing.is_some_and(|o| o.t0 == cue.landing));
        self.cue = landed
            .or_else(|| self.cue_landing(now).filter(|cue| cue.first_beat >= now || goes_on(cue)));
        if let Some(last) = last.filter(|last| last.first_beat <= now && now < last.landing) {
            if !self.cue.is_some_and(|cue| cue.same(&last)) {
                self.cue_return = Some((now, self.cue_gain(&last, now)));
            }
        }
        self.cue
    }

    /// The guide's own gain a cue asks for at engine time `t`: full before the bar, 50 ms down at its first beat,
    /// silent until the landing, then the 5 ms splice fade back (CORE-API 11, 2026-11-30 player phase 5).
    fn cue_gain(&self, cue: &CueLanding, t: u64) -> f32 {
        let duck_end = cue.first_beat + self.cue_duck;
        let back_end = cue.landing + self.splice_len;
        if t < cue.first_beat {
            1.0
        } else if t < duck_end {
            (1.0 - (t - cue.first_beat) as f32 / self.cue_duck as f32).max(0.0)
        } else if t < cue.landing {
            0.0
        } else if t < back_end {
            (self.splice_back(cue.landing, t) * std::f32::consts::FRAC_PI_2).sin()
        } else {
            1.0
        }
    }

    /// The progress of the guide's splice fade back from a `landing`, at engine time `t`.
    fn splice_back(&self, landing: u64, t: u64) -> f32 {
        ((t - landing) as f32 / self.splice_len as f32).min(1.0)
    }

    /// Adds the block's spoken cue to the plan: the words of the last bar before an accepted landing, and the guide's
    /// own gain while they say it (CORE-API 11, 2026-11-30 player phase 5).
    fn emit_cues(&mut self, t0: u64, frames: u32, plan: &mut RenderPlan) {
        let end = t0 + frames as u64;
        let cue = self.take_cue(t0);
        // A cue the machine ended after its words began: they fade in 50 ms and the guide comes back with them.
        if let Some((at, from)) = self.cue_return {
            if at < end {
                plan.cue_stop = Some(CueStop { frame: at.saturating_sub(t0) as u32, len: self.cue_back as u32 });
                self.emit_guide_return(t0, end, at, from, plan);
            }
            if at + self.cue_back <= end {
                self.cue_return = None;
            }
        }
        // The cue's act landed in an earlier block: its splice fade back runs to its end all the same, also with another
        // cue ahead, so the guide never steps up at a block line (CORE-API 11, 2026-11-30 player phase 5).
        if let Some(at) = self.cue_splice {
            let b = (at + self.splice_len).min(end);
            if b > t0 {
                plan.push_guide(0, (b - t0) as u32, self.splice_back(at, t0), self.splice_back(at, b), true);
            }
            if at + self.splice_len <= end {
                self.cue_splice = None;
            }
        }
        let Some(cue) = cue else { return };
        if cue.first_beat >= end || cue.landing + self.splice_len <= t0 {
            return;
        }
        self.emit_guide(t0, end, &cue, plan);
        // No word plays on past its landing (the 5 ms splice fade ends them).
        if (t0..end).contains(&cue.landing) {
            plan.cue_stop = Some(CueStop { frame: (cue.landing - t0) as u32, len: self.splice_len as u32 });
            // The splice fade back outlives this block: the next one carries its rest.
            self.cue_splice = (cue.landing + self.splice_len > end).then_some(cue.landing);
        }
        let Some(m) = self.main else { return };
        let Some(song) = self.song_in(m.song, m.retired) else { return };
        let tl = &song.timeline;
        let landing_pos = m.pos(cue.landing);
        // The section's word on the bar's first beat, the numbers on the beats after it, on the song's grid, so a
        // tempo change inside the bar moves them with it (CORE-API 11, 2026-11-30 player phase 5).
        let mut p = m.pos(t0).max(cue.bar);
        for _ in 0..MAX_CUE_BEATS {
            let Some(line) = tl.line_at_or_after(p, Grid::Beat) else { break };
            if line >= landing_pos {
                break;
            }
            let time = m.time_of(line);
            if time >= end {
                break;
            }
            if time >= t0 && time >= cue.first_beat {
                let word = if line == cue.bar {
                    Some(cue.word)
                } else {
                    crate::cues::number_slot(tl.bar_beat(line).beat)
                };
                if let Some(word) = word {
                    let _ = plan.cues.try_push(CueHit { word, frame: (time - t0) as u32 });
                }
            }
            p = line + 1;
        }
    }

    /// The guide's own gain over this block, as the plan's ramps: a block the cue does not touch carries none, and
    /// every frame then plays at full level (CORE-API 11, 2026-11-30 player phase 5).
    fn emit_guide(&self, t0: u64, end: u64, cue: &CueLanding, plan: &mut RenderPlan) {
        let bounds = [cue.first_beat, cue.first_beat + self.cue_duck, cue.landing, cue.landing + self.splice_len];
        let mut a = t0;
        for b in bounds {
            let b = b.clamp(t0, end);
            if b > a {
                self.guide_piece(cue, a, b, t0, plan);
                a = b;
            }
        }
        if end > a {
            self.guide_piece(cue, a, end, t0, plan);
        }
    }

    /// One piece of the guide's curve at a block frame: the splice fade back rides its progress, every other piece
    /// its two gains (CORE-API 11, 2026-11-30 player phase 5).
    fn guide_piece(&self, cue: &CueLanding, a: u64, b: u64, t0: u64, plan: &mut RenderPlan) {
        let (frame, len) = ((a - t0) as u32, (b - a) as u32);
        if a >= cue.landing {
            plan.push_guide(frame, len, self.splice_back(cue.landing, a), self.splice_back(cue.landing, b), true);
        } else {
            plan.push_guide(frame, len, self.cue_gain(cue, a), self.cue_gain(cue, b), false);
        }
    }

    /// The guide's way back after a cue ended: 50 ms from the gain it was at to full, straight (CORE-API 11,
    /// 2026-11-30 player phase 5).
    fn emit_guide_return(&self, t0: u64, end: u64, at: u64, from: f32, plan: &mut RenderPlan) {
        let a = at.max(t0);
        let b = (at + self.cue_back).min(end);
        if b <= a {
            return;
        }
        let gain = |t: u64| from + (1.0 - from) * (((t - at) as f32 / self.cue_back as f32).min(1.0));
        plan.push_guide((a - t0) as u32, (b - a) as u32, gain(a), gain(b), false);
    }

    /// Applies a command accepted at engine sample `now` (a block boundary); `by` is who sent it ("Ana (leader)").
    /// Returns the events it caused (at least `Changed` when accepted), or the error code to reply with. Never
    /// allocates or frees (the audio thread calls it); `by` is kept up to `BY_CAPACITY` bytes.
    pub fn apply(&mut self, cmd: &TransportCmd, by: &str, now: u64) -> Result<AppliedEvents, ErrorCode> {
        let now = now.max(self.last_t);
        self.last_t = now;
        self.free_retired();
        // While the tracks fade out every transport command but `stop now` and `transport.unfade` is `busy`
        // (CORE-API 11, 2026-11-27 wave 2, 2026-11-30); `by` stays the one who started the fade.
        let fading = self.main.is_some_and(|m| m.gains.fade.is_some());
        let allowed = matches!(
            cmd,
            TransportCmd::Unfade | TransportCmd::Stop(TransportStop { when: StopWhen::Now, .. })
        );
        if fading && !allowed {
            return Err(ErrorCode::Busy);
        }
        match cmd {
            TransportCmd::Play(p) => self.cmd_play(p, by, now)?,
            TransportCmd::Cue(c) => {
                if self.main.is_some() {
                    return Err(ErrorCode::Busy);
                }
                let key = self.catalog.song_key(&c.song_id).ok_or(ErrorCode::NotFound)?;
                let song = self.song_in(key, None).ok_or(ErrorCode::NotFound)?;
                let section = named_section(song, c.from_section.as_deref())?;
                self.cued = Some((key, section));
            }
            TransportCmd::Stop(s) => self.cmd_stop(s, by, now)?,
            TransportCmd::Jump(j) => self.cmd_jump(j, by, now)?,
            TransportCmd::Seek(s) => self.cmd_seek(s, now)?,
            TransportCmd::Loop(l) => {
                let m = self.playing_main()?;
                let song = self.main_song().ok_or(ErrorCode::NotFound)?;
                let tl = &song.timeline;
                let section = tl.section_index(&l.section_id).ok_or(ErrorCode::NotFound)?;
                let block = self.repeat_block(&m, section);
                let span = self.span_to_repeat(&m, section, block)?;
                if l.on {
                    let line = (span.1 <= m.pos(now)).then(|| self.next_line(&m, tl, now, Grid::Bar));
                    let back = ActKind::Jump { pos: block.map(|_| span.0), block, section, adopt: None };
                    self.loop_back(line, back);
                    self.repeat =
                        Some(Repeat { section, block, vamp: false, exiting: false, remaining: None, passes: 1 });
                } else {
                    self.repeat = self.repeat.filter(|r| r.vamp);
                    self.drop_loop_back();
                }
            }
            TransportCmd::Vamp(v) => {
                let m = self.playing_main()?;
                if v.on {
                    let song = self.main_song().ok_or(ErrorCode::NotFound)?;
                    let section = song.timeline.section_at(m.pos(now)).ok_or(ErrorCode::NotFound)?;
                    let block = self.repeat_block(&m, section);
                    self.repeat =
                        Some(Repeat { section, block, vamp: true, exiting: false, remaining: None, passes: 1 });
                    // The vamp asked for last runs: it replaces a loop's jump back (CORE-API 11).
                    self.drop_loop_back();
                } else if let Some(r) = self.repeat.as_mut().filter(|r| r.vamp) {
                    r.exiting = true;
                }
            }
            TransportCmd::Repeat(r) => {
                let m = self.playing_main()?;
                let song = self.main_song().ok_or(ErrorCode::NotFound)?;
                let tl = &song.timeline;
                if r.mode == RepeatMode::Off {
                    // It ends and play goes on, whatever started it (CORE-API 11, 2026-11-30): a loop and a repeat
                    // go at once; a vamp ends at its section's end and stays shown until then.
                    self.repeat = self.repeat.filter(|rep| rep.vamp).map(|rep| Repeat { exiting: true, ..rep });
                    self.drop_loop_back();
                } else {
                    let pos = m.pos(now);
                    let section = match &r.section_id {
                        Some(id) => tl.section_index(id).ok_or(ErrorCode::NotFound)?,
                        None => tl.section_at(pos).ok_or(ErrorCode::NotFound)?,
                    };
                    let block = self.repeat_block(&m, section);
                    let span = self.span_to_repeat(&m, section, block)?;
                    let line = (span.1 <= pos).then(|| self.next_line(&m, tl, now, Grid::Bar));
                    let back = ActKind::Jump { pos: block.map(|_| span.0), block, section, adopt: None };
                    self.loop_back(line, back);
                    self.repeat = Some(Repeat {
                        section,
                        block,
                        vamp: false,
                        exiting: false,
                        remaining: (r.mode == RepeatMode::Once).then_some(1),
                        passes: 1,
                    });
                }
            }
            TransportCmd::Unfade => {
                // Only while the tracks fade out (else `not_playing`), from the gain the fade reached (CORE-API 11,
                // 2026-11-30).
                let m = self.playing_main()?;
                if m.gains.fade.is_none() {
                    return Err(ErrorCode::NotPlaying);
                }
                let (len, splice_len) = (self.unfade_len, self.splice_len);
                // Both songs come back, each to where its own gain would be (CORE-API 11, 2026-11-30).
                let back = |gains: &Gains| {
                    let unfade = Unfade { t0: now, len, from: gains.gain(now, splice_len) };
                    Gains { unfade: Some(unfade), ..Gains::default() }
                };
                if let Some(m) = self.main.as_mut() {
                    m.gains = back(&m.gains);
                }
                if let Some(o) = self.outgoing.as_mut() {
                    o.gains = back(&o.gains);
                }
            }
            TransportCmd::GoNext(g) => self.cmd_go_next(g, by, now)?,
            TransportCmd::Click(cl) => self.cmd_click(cl, by, now)?,
            TransportCmd::Cancel(c) => {
                // A fade out cannot be cancelled (`busy`, above); an entry that already happened or that is unknown
                // never starts anything (CORE-API 11, 2026-11-30).
                if self.launch.is_some_and(|l| l.entry.id != 0 && l.entry.id == c.queue_id) {
                    // A start the click waits for is dropped and the click plays on (CORE-API 11, 2026-11-30 player
                    // phase 3).
                    self.launch = None;
                } else if self.pending.is_some_and(|a| a.entry.id != 0 && a.entry.id == c.queue_id) {
                    self.pending = None;
                } else if self.next.is_some_and(|n| n.entry.id != 0 && n.entry.id == c.queue_id) {
                    self.next = None;
                } else {
                    return Err(ErrorCode::NotFound);
                }
            }
            TransportCmd::Select(s) => {
                let list = self.catalog.setlist_index(&s.setlist_id).ok_or(ErrorCode::NotFound)?;
                let index = match (s.index, s.item_id.as_deref()) {
                    (Some(index), None) => index,
                    (None, Some(id)) => self.catalog.setlists[list]
                        .items
                        .iter()
                        .position(|item| item.id == id)
                        .ok_or(ErrorCode::NotFound)? as u32,
                    // Exactly one of the two names the item (CORE-API 11, 2026-11-30).
                    _ => return Err(ErrorCode::BadMessage),
                };
                if index as usize >= self.catalog.setlists[list].items.len() {
                    return Err(ErrorCode::NotFound);
                }
                self.choose((list, index), by);
            }
            TransportCmd::Next | TransportCmd::Prev => {
                let base = if self.main.is_some() { self.next.map(|n| n.item).or(self.sel) } else { self.sel };
                let (list, index) = base.ok_or(ErrorCode::NotFound)?;
                let len = self.setlist_at(list).map_or(0, |s| s.items.len());
                let target = if *cmd == TransportCmd::Next { index.checked_add(1) } else { index.checked_sub(1) };
                let target = target.filter(|&i| (i as usize) < len).ok_or(ErrorCode::NotFound)?;
                self.choose((list, target), by);
            }
        }
        Ok(self.accepted(by))
    }

    /// `transport.play`: starts the ready item, or the row chosen while a start waited.
    fn cmd_play(&mut self, p: &TransportPlay, by: &str, now: u64) -> Result<(), ErrorCode> {
        // A start that waits for its audio has not begun: this one replaces it (CORE-API 11, 2026-11-30).
        let busy = match self.click {
            Some(_) => self.launch.is_some(),
            None => self.main.is_some_and(|m| m.wait.is_none()),
        };
        if busy {
            return Err(ErrorCode::Busy);
        }
        // A row chosen while it waited is what play starts now, as after a stop.
        let chosen = self.next.filter(|_| self.main.is_some()).map(|n| n.item);
        let (key, item, start_section, bars) = match chosen {
            Some(item) => self.armed_item(item)?,
            None => self.armed()?,
        };
        let song = self.song_in(key, None).ok_or(ErrorCode::NotFound)?;
        let section = named_section(song, p.from_section.as_deref())?;
        if !can_start(song, item.and_then(|i| self.row(i)), section) {
            return Err(ErrorCode::NotFound);
        }
        let armed = (key, item, section.or(start_section), bars);
        if self.click.is_some() {
            // Only the click runs: the start waits for its next bar line (CORE-API 11, 2026-11-30 player
            // phase 3).
            self.queue_start(now, by, armed);
        } else {
            self.clear_play();
            self.start(now, armed);
        }
        Ok(())
    }

    /// `transport.stop` in each of its forms: now, at the bar, at the section's end, or as a fade.
    fn cmd_stop(&mut self, s: &TransportStop, by: &str, now: u64) -> Result<(), ErrorCode> {
        // A fade's own length, 500..15000 ms (CORE-API 11, 2026-11-30).
        if let Some(ms) = s.fade_ms {
            if s.when != StopWhen::Fade {
                return Err(ErrorCode::BadMessage);
            }
            if !FADE_OUT_MS.contains(&ms) {
                return Err(ErrorCode::OutOfRange);
            }
        }
        // An outgoing song left sounding when nothing else plays is cut by a stop in any form (CORE-API 11,
        // 2026-11-30).
        let leftover = self.main.is_none() && self.outgoing.is_some();
        if leftover {
            self.end_outgoing(now);
        }
        if let Some(c) = self.click {
            // Nothing has a level to ramp or fade: every form of stop ends the click, `bar` and `section_end`
            // on its next bar line (CORE-API 11, 2026-11-30 player phase 3).
            let at = match s.when {
                StopWhen::Bar | StopWhen::SectionEnd => At::Time(c.time_of(c.bar_line_at_or_after(now))),
                StopWhen::Now | StopWhen::Fade => At::Time(now),
            };
            self.queue_act(ActKind::Stop, at, by);
            // The last command wins: the stop ends the click, so a start that waited for the same bar line
            // is dropped.
            self.launch = None;
        } else if leftover {
            // That was all there was to stop.
        } else if s.when == StopWhen::Fade && self.main.is_none_or(|m| m.wait.is_none()) {
            // Playing only (`not_playing` while stopped or counting in); the whole song fades over its own
            // length, the show's setting when it names none (CORE-API 11, 2026-11-30).
            let m = self.playing_main()?;
            let ms = s.fade_ms.unwrap_or(FADE_OUT_DEFAULT_MS);
            let from = m.gain(now, self.splice_len);
            let entry = self.new_entry(by);
            let len = ms_to_samples(ms as f64).max(1);
            if let Some(m) = self.main.as_mut() {
                // A fade that starts inside a 5 ms splice fade-in drops the rest of that fade-in, and one
                // that starts during an unfade goes on from the gain that unfade reached (our reading).
                m.gains = Gains { fade: Some(FadeRun { t0: now, len, from, entry }), ..Gains::default() };
            }
            // Both songs of a transition fade (CORE-API 11, 2026-11-30): each from its own gain (the
            // transition's share stays beside it).
            if let Some(o) = self.outgoing.as_mut() {
                let from = o.gains.gain(now, self.splice_len);
                let fade = FadeRun { t0: now, len, from, entry: NOT_SHOWN };
                o.gains = Gains { fade: Some(fade), ..Gains::default() };
            }
            // The fade is now what happens: it replaces a queued jump, stop or loop-back.
            self.pending = None;
        } else if let Some(m) = self.main {
            let at = if m.counting || !m.started || s.when == StopWhen::Now {
                At::Time(now)
            } else {
                let tl = &self.main_song().ok_or(ErrorCode::NotFound)?.timeline;
                match s.when {
                    StopWhen::Bar => self.next_line(&m, tl, now, Grid::Bar),
                    _ => At::Pos(self.section_end(&m, tl, m.pos(now))),
                }
            };
            self.queue_act(ActKind::Stop, at, by);
        }
        Ok(())
    }

    /// `transport.jump`: queues the jump to a section or to an arrangement block.
    fn cmd_jump(&mut self, j: &TransportJump, by: &str, now: u64) -> Result<(), ErrorCode> {
        let m = self.playing_main()?;
        let song = self.main_song().ok_or(ErrorCode::NotFound)?;
        let tl = &song.timeline;
        let pos = m.pos(now);
        // A jump reads the current catalog's arrangement: it moves the play onto it (CORE-API 11,
        // 2026-11-30 player phase 5).
        let jump_arr = self.jump_arr(&m);
        // Exactly one of a section and a block names where to (CORE-API 11, 2026-11-30 player phase 5).
        let kind = match (&j.section_id, &j.block_id) {
            (Some(_), Some(_)) | (None, None) => return Err(ErrorCode::BadMessage),
            (Some(id), None) => match jump_arr {
                // With an arrangement a section jump plays the next block of that section, else the nearest
                // earlier one (CORE-API 11, 2026-11-30 player phase 5).
                Some((index, a, fresh)) => {
                    let song = self.jump_song(&m, fresh.then_some(index)).ok_or(ErrorCode::NotFound)?;
                    let section = song.timeline.section_index(id).ok_or(ErrorCode::NotFound)?;
                    let block = a.block_of_section(section, m.block()).ok_or(ErrorCode::NotFound)?;
                    jump_to_block(index, a, fresh, block)
                }
                None => {
                    let section = tl.section_index(id).ok_or(ErrorCode::NotFound)?;
                    // Nothing plays past the song's end as it plays (CORE-API 11, 2026-11-30).
                    if tl.sections()[section].start_sample >= m.song_end {
                        return Err(ErrorCode::NotFound);
                    }
                    ActKind::Jump { pos: None, block: None, section, adopt: None }
                }
            },
            (None, Some(id)) => {
                let (index, a, fresh) = jump_arr.ok_or(ErrorCode::NotFound)?;
                jump_to_block(index, a, fresh, a.block_index(id).ok_or(ErrorCode::NotFound)?)
            }
        };
        let at = match j.at {
            JumpAt::Now => At::Time(now),
            JumpAt::Bar => self.next_line(&m, tl, now, Grid::Bar),
            JumpAt::Beat => self.next_line(&m, tl, now, Grid::Beat),
            JumpAt::SectionEnd => At::Pos(self.section_end(&m, tl, pos)),
        };
        // A jump at the section's end ends the repeat that runs on that section (CORE-API 11, 2026-11-30).
        if j.at == JumpAt::SectionEnd {
            let playing = tl.section_at(pos);
            self.repeat = self.repeat.filter(|r| Some(r.section) != playing);
        }
        self.queue_act(kind, at, by);
        Ok(())
    }

    /// `transport.seek`: to a song position, or to an arrangement position while an arrangement plays.
    fn cmd_seek(&mut self, s: &TransportSeek, now: u64) -> Result<(), ErrorCode> {
        let m = self.playing_main()?;
        let song = self.main_song().ok_or(ErrorCode::NotFound)?;
        let tl = &song.timeline;
        // A song position, or the arrangement position while an arrangement plays: exactly one
        // (CORE-API 11, 2026-11-30 player phase 5).
        let (block, position) = match (s.position, s.arr_position) {
            (Some(_), Some(_)) | (None, None) => return Err(ErrorCode::BadMessage),
            (Some(p), None) => match self.arr_of(&m) {
                // An arrangement plays: a song position is not what a seek takes.
                Some(_) => return Err(ErrorCode::BadMessage),
                // Only a longer re-import has anything past the song's end as it plays (CORE-API 11,
                // 2026-11-30).
                None if p >= m.song_end && tl.length() > m.song_end => return Err(ErrorCode::NotFound),
                None => (None, p),
            },
            (None, Some(arr_pos)) => match self.arr_of(&m) {
                Some(a) => {
                    let (block, pos) = a.from_arr(arr_pos.min(a.length())).ok_or(ErrorCode::NotFound)?;
                    (Some(block), pos)
                }
                // Nothing of the sort plays: there is no arrangement position.
                None => return Err(ErrorCode::NotFound),
            },
        };
        // Clamped to the song as it plays; the loop or vamp ends unless the position is inside the repeated
        // section (the repeated block, in an arrangement).
        let position = position.min(m.song_end);
        let inside = match (self.repeat, self.arr_of(&m)) {
            (Some(r), Some(a)) => {
                r.block == block && block.and_then(|b| a.blocks().get(b)).is_some_and(|b| position < b.end)
            }
            (Some(r), None) => tl
                .sections()
                .get(r.section)
                .is_some_and(|sec| position >= sec.start_sample && position < sec.end_sample),
            (None, _) => false,
        };
        if !inside {
            self.repeat = None;
        }
        // At once, with the splice `transport.jump {at: now}` makes; it replaces anything queued.
        let kind = ActKind::Seek { pos: position, block };
        self.pending = Some(Act { kind, at: At::Time(now), by_loop: false, entry: NOT_SHOWN });
        Ok(())
    }

    /// `transport.go_next`: queues the crossfade to the next item, or the ready item's start while only the click runs.
    fn cmd_go_next(&mut self, g: &TransportGoNext, by: &str, now: u64) -> Result<(), ErrorCode> {
        // A crossfade to the next item now, at the next bar line of the playing song (CORE-API 11,
        // 2026-11-30): `busy` while a transition runs, `not_found` without a next item.
        if self.click.is_some() {
            // Nothing plays to crossfade: the ready item waits for the click's next bar line and starts
            // there (`fade_ms` is unused; CORE-API 11, 2026-11-30 player phase 3).
            if self.launch.is_some() {
                return Err(ErrorCode::Busy);
            }
            let armed = self.armed()?;
            self.song_in(armed.0, None).ok_or(ErrorCode::NotFound)?;
            self.queue_start(now, by, armed);
            return Ok(());
        }
        if self.outgoing.is_some() {
            return Err(ErrorCode::Busy);
        }
        // A transition due in this block starts on that bar line and would drop the press with it: `busy`
        // (CORE-API 11, 2026-12-01).
        if self.transition_due(now.saturating_add(self.block)).is_some() {
            return Err(ErrorCode::Busy);
        }
        let m = self.playing_main()?;
        let ms = g.fade_ms.unwrap_or(FADE_OUT_DEFAULT_MS);
        if !TRANSITION_MS.contains(&ms) {
            return Err(ErrorCode::OutOfRange);
        }
        let target = self.next_item_after(m).ok_or(ErrorCode::NotFound)?;
        // Its song must be in the catalog: a press that could start nothing is `not_found`.
        self.item_song(target).ok_or(ErrorCode::NotFound)?;
        let tl = &self.main_song().ok_or(ErrorCode::NotFound)?.timeline;
        let at = self.next_line(&m, tl, now, Grid::Bar);
        self.queue_act(ActKind::GoNext { ms }, at, by);
        Ok(())
    }

    /// `transport.click`: starts, changes or stops the click on its own.
    fn cmd_click(&mut self, cl: &TransportClick, by: &str, now: u64) -> Result<(), ErrorCode> {
        // The click on its own (CORE-API 11, 2026-11-30 player phase 3): 20..300 bpm and 2..12 beats to a
        // bar, else `out_of_range`.
        if let Some(bpm) = cl.bpm {
            if !BPM.contains(&bpm) {
                return Err(ErrorCode::OutOfRange);
            }
        }
        if let Some(beats) = cl.beats {
            if !CLICK_BEATS.contains(&beats) {
                return Err(ErrorCode::OutOfRange);
            }
        }
        if !cl.on {
            // It stops when it runs (else `not_playing`): nothing has a level to ramp, so the stop is now.
            if self.click.is_none() {
                return Err(ErrorCode::NotPlaying);
            }
            self.queue_act(ActKind::Stop, At::Time(now), by);
            self.launch = None;
        } else if let Some(c) = self.click {
            // It changes from its next beat on: the grid re-anchors on the beat that comes next, so no beat
            // moves and the bar counts go on (CORE-API 11, 2026-11-30 player phase 3).
            let at = c.time_of(c.next).max(now);
            let (bar, beat) = c.bar_beat(c.next);
            let (bpm, beats) = (cl.bpm.unwrap_or(c.bpm), cl.beats.unwrap_or(c.beats));
            let click = Click { t0: at, next: 0, first_bar: bar, first_beat: beat, bpm, beats };
            self.click = Some(click);
            // A start or a stop that waits for the bar line moves with the grid: the old line is a plain beat
            // of the new one, or no beat at all, and starting or stopping there would cut the click mid-bar
            // (CORE-API 11, 2026-11-30 player phase 3). Its `bars_left` counts to the new line with the click.
            let line = click.time_of(click.bar_line_at_or_after(now));
            if let Some(l) = self.launch.as_mut() {
                l.at = line;
            }
            if let Some(act) = self.pending.as_mut().filter(|act| act.at != At::Time(now)) {
                act.at = At::Time(line);
            }
        } else if self.main.is_some() {
            // A running song has the stage (CORE-API 11, 2026-11-30 player phase 3).
            return Err(ErrorCode::Busy);
        } else {
            // Stopped: it starts at once, the first click accented, bar 1 beat 1.
            self.click = Some(Click {
                t0: now,
                next: 0,
                first_bar: 1,
                first_beat: 1,
                bpm: cl.bpm.unwrap_or(CLICK_BPM_DEFAULT),
                beats: cl.beats.unwrap_or(CLICK_BEATS_DEFAULT),
            });
            self.pending = None;
            self.launch = None;
        }
        Ok(())
    }

    /// What an accepted command caused: `Changed`, and who sent it (the queue shows it).
    fn accepted(&mut self, by: &str) -> AppliedEvents {
        self.by = trimmed(by);
        let mut events = AppliedEvents::new();
        events.push(TransportEvent::Changed);
        events
    }

    /// A new queue entry: the machine's next id (a number that only grows, so a mirror fed the same commands makes
    /// the same ids) and who pressed it (CORE-API 11, 2026-11-30).
    fn new_entry(&mut self, by: &str) -> Entry {
        self.next_id += 1;
        Entry { id: self.next_id, by: trimmed(by) }
    }

    /// Queues what `by` pressed: the last command wins.
    fn queue_act(&mut self, kind: ActKind, at: At, by: &str) {
        let entry = self.new_entry(by);
        self.pending = Some(Act { kind, at, by_loop: false, entry });
    }

    /// A loop or a repeat on a section the playhead has passed first jumps back to its start at the next bar, `line`;
    /// on any other (None) there is nothing to jump back to. The latest wins: it replaces a jump back an earlier one
    /// queued (CORE-API 11).
    fn loop_back(&mut self, line: Option<At>, kind: ActKind) {
        match line {
            Some(at) => self.pending = Some(Act { kind, at, by_loop: true, entry: NOT_SHOWN }),
            None => self.drop_loop_back(),
        }
    }

    fn drop_loop_back(&mut self) {
        self.pending = self.pending.filter(|a| !a.by_loop);
    }

    /// The line a press at engine time `now` waits for: the first one at least one engine block ahead, or the song's
    /// end. Past the end of the block that plays it is a line of arrangement time, since the song's own grid does not go
    /// on there (CORE-API 11, 2026-11-30 player phase 5).
    fn next_line(&self, m: &Main, tl: &Timeline, now: u64, grid: Grid) -> At {
        let pos = m.pos(now);
        let line = tl.line_at_or_after(pos + self.block, grid).unwrap_or(m.song_end);
        match (self.arr_of(m), self.block_of(m)) {
            (Some(arr), Some(b)) if line > b.end => {
                let end = b.arr_start + (b.end - b.start);
                let cur = arr.arr_position(m.block(), pos).unwrap_or(end);
                let line = self.arr_line(tl, arr, end.max(cur + self.block), grid).unwrap_or(arr.length());
                // A pass that repeats the block ends with it: the act happens there.
                match self.repeat.filter(|r| !r.exiting && r.block == Some(m.block())) {
                    Some(_) => At::Pos(b.end),
                    None => At::Time(now.saturating_add(line.saturating_sub(cur))),
                }
            }
            _ => At::Pos(line),
        }
    }

    /// The end of the section that plays at song position `pos`; in no section the next section's start, else the
    /// song's end (CORE-API 11, 2026-11-30). With an arrangement it is the end of the block that plays (player phase 5).
    fn section_end(&self, m: &Main, tl: &Timeline, pos: u64) -> u64 {
        if let Some(arr) = self.arr_of(m) {
            return arr.blocks().get(m.block()).map_or(m.song_end, |b| b.end);
        }
        match tl.section_at(pos) {
            Some(i) => tl.sections()[i].end_sample,
            None => tl.sections().iter().map(|s| s.start_sample).find(|&start| start > pos).unwrap_or(m.song_end),
        }
    }

    /// Queues a start for the click's next bar line (CORE-API 11, 2026-11-30 player phase 3): the start waits there,
    /// where the click ends and the new song's count-in, or the song itself, begins. The last command wins, as
    /// everywhere: it drops the stop that was queued for the click.
    fn queue_start(&mut self, now: u64, by: &str, armed: Armed) {
        let at = self.click.map_or(now, |c| c.time_of(c.bar_line_at_or_after(now)));
        let entry = self.new_entry(by);
        self.pending = None;
        self.launch = Some(Launch { at, armed, entry });
    }

    /// Selects a setlist item: the current one when stopped, else the next one (never cuts the song).
    fn choose(&mut self, item: (usize, u32), by: &str) {
        let entry = self.new_entry(by);
        if self.main.is_some() {
            self.next = Some(NextItem { item, entry });
        } else {
            self.sel = Some(item);
            self.next = None;
            self.cued = None;
        }
    }

    /// The main play for jump / loop / vamp: `not_playing` when stopped or counting in.
    fn playing_main(&self) -> Result<Main, ErrorCode> {
        match self.main {
            Some(m) if !m.counting && m.started => Ok(m),
            _ => Err(ErrorCode::NotPlaying),
        }
    }

    /// What play starts: the cued song, else the current setlist item.
    fn armed(&self) -> Result<Armed, ErrorCode> {
        if let Some((key, section)) = self.cued {
            return Ok((key, None, section, 0));
        }
        self.armed_item(self.sel.ok_or(ErrorCode::NotFound)?)
    }

    /// What a setlist item starts.
    fn armed_item(&self, selected: (usize, u32)) -> Result<Armed, ErrorCode> {
        let item = self.row(selected).ok_or(ErrorCode::NotFound)?;
        // A transition's length outside 500..15000 ms is refused here, as `setlist.save` refuses it (CORE-API 11,
        // 2026-11-30).
        if item.transition_ms.is_some_and(|ms| !TRANSITION_MS.contains(&ms)) {
            return Err(ErrorCode::OutOfRange);
        }
        let key = self.catalog.song_key(&item.song_id).ok_or(ErrorCode::NotFound)?;
        let song = self.song_in(key, None).ok_or(ErrorCode::NotFound)?;
        let section = named_section(song, item.start_section.as_deref())?;
        Ok((key, Some(selected), section, item.count_in_bars))
    }

    /// What follows the playing item by itself when it ends (an `auto_next` row, or a transition that did not start).
    fn follower(&self, m: &Main) -> Option<Armed> {
        let transition = m.item.and_then(|i| self.row(i)).map_or(Transition::Stop, |item| item.transition);
        if transition != Transition::AutoNext && !m.held && !transition.fades() {
            return None;
        }
        self.armed_item(self.next_item_after(*m)?).ok()
    }

    /// A start due at engine time `t`: it begins there when its audio is loaded, else it waits (CORE-API 11, 2026-11-30).
    fn start(&mut self, t: u64, armed: Armed) {
        let (key, item, section, bars) = armed;
        let start = self.start_at(key, item, section);
        self.start_main(t, key, item, start, bars);
        if self.go != Some(StartDue { song: key, start }) {
            if let Some(m) = self.main.as_mut() {
                m.wait = Some(Wait { due: t, section, bars });
            }
        }
    }

    /// A start that waits is put off to engine time `t`.
    fn put_off(&mut self, t: u64) {
        if let Some(m) = self.main.as_mut().filter(|m| m.wait.is_some()) {
            m.play_t = t;
            m.anchor.t = t + m.count_in.stems_at;
        }
    }

    /// A start that waits begins at engine time `t`: its count-in, or its first sample, is there.
    fn begin_start(&mut self, t: u64, frame: u32, plan: &mut RenderPlan) {
        self.put_off(t);
        if self.main.as_mut().and_then(|m| m.wait.take()).is_some_and(|w| w.due < t) {
            plan.mark(frame, TransportEvent::Changed);
        }
    }

    /// Nothing plays any more: what was queued on it goes, and a row chosen while it played is the current one.
    fn clear_play(&mut self) {
        self.pending = None;
        self.repeat = None;
        if let Some(next) = self.next.take() {
            self.sel = Some(next.item);
            self.cued = None;
        }
    }

    /// Starts `key` at engine time `t` from song position `start` with `bars` count-in bars (no allocation).
    fn start_main(&mut self, t: u64, key: SongKey, item: Option<(usize, u32)>, start: u64, bars: u8) {
        let Some(song) = self.song_in(key, None) else { return };
        let count_in = song.timeline.count_in_parts(start, bars);
        let arr = self.arr_for(key, item, start);
        let song_end = song.timeline.length();
        let own_end = item.and_then(|i| self.row(i)).and_then(|row| song.end_section(row));
        let end = own_end.map_or(song_end, |end| end.min(song_end));
        self.main = Some(Main {
            song: key,
            retired: None,
            item,
            end,
            song_end,
            play_t: t,
            count_in,
            next_click: 0,
            anchor: Anchor { t: t + count_in.stems_at, pos: start },
            started: false,
            counting: count_in.clicks > 0,
            wait: None,
            gains: Gains::default(),
            transition: None,
            held: false,
            arr,
        });
        self.pending = None;
        self.repeat = None;
    }

    /// The arrangement and block a start from `start` plays (CORE-API 11, 2026-11-30 player phase 5): the item's
    /// `arrangement_id` and the block that holds `start`. None plays the recording as it is.
    fn arr_for(&self, key: SongKey, item: Option<(usize, u32)>, start: u64) -> Option<(usize, usize)> {
        let song = self.song_in(key, None)?;
        let index = song.arrangement_index(self.row(item?)?)?;
        Some((index, song.arrangements[index].block_at(start)?))
    }

    /// The arrangement a playing song plays, if one does.
    fn arr_of(&self, m: &Main) -> Option<&ArrTimeline> {
        self.song_in(m.song, m.retired)?.arrangements.get(m.arr?.0)
    }

    /// The block of its arrangement a playing song plays, if it plays one.
    fn block_of(&self, m: &Main) -> Option<&ArrBlock> {
        self.arr_of(m)?.blocks().get(m.block())
    }

    /// The position a start from `section` plays (CORE-API 11, 2026-11-30 player phase 5): with an arrangement, the
    /// first block of that section (its first block when no section is named), else the section's start or 0.
    fn start_at(&self, key: SongKey, item: Option<(usize, u32)>, section: Option<usize>) -> u64 {
        let Some(song) = self.song_in(key, None) else { return 0 };
        song.start_of(section, item.and_then(|i| self.row(i)).and_then(|row| song.arrangement_of(row)))
    }

    /// The song position a playing item ends at: its arrangement's end, else its own (`Main::end`).
    fn item_end(&self, m: &Main) -> u64 {
        self.arr_of(m).map_or(m.end(), |arr| arr.end())
    }

    /// True while a repeat holds the song (CORE-API 11, 2026-11-30): its way back comes before the item's end, or it
    /// first jumps back to a section the playhead has passed.
    fn repeat_holds(&self, m: &Main) -> bool {
        let Some(r) = self.repeat.filter(|r| !r.exiting) else { return false };
        if self.pending.is_some_and(|act| act.by_loop) {
            return true;
        }
        match m.arr {
            Some((_, playing)) => r.block.is_some_and(|block| block >= playing),
            None => self.repeat_end(m, m.pos(self.last_t)).is_some(),
        }
    }

    /// The item that follows the playing one: the one a `setlist.select` / `next` queued, else the next row of
    /// its own list (CORE-API 11, 2026-11-30).
    fn next_item_after(&self, m: Main) -> Option<(usize, u32)> {
        let following = m.item.and_then(|(s, i)| {
            let len = self.setlist_at(s)?.items.len();
            ((i as usize) + 1 < len).then_some((s, i + 1))
        });
        self.next.map(|n| n.item).or(following)
    }

    /// The song position an item starts at: its arrangement's first block of `start_section`, else its
    /// `start_section`'s start, else 0 (CORE-API 11, 2026-11-30 player phase 5).
    fn item_start(&self, item: (usize, u32)) -> Option<u64> {
        let it = self.row(item)?;
        let key = self.catalog.song_key(&it.song_id)?;
        Some(self.song_in(key, None)?.item_start(it))
    }

    /// The arrangement a jump works in (`jump_arr`, below).
    fn jump_arr(&self, m: &Main) -> Option<(usize, &ArrTimeline, bool)> {
        jump_arr(self.song_in(m.song, None), self.song_in(m.song, m.retired)?, m.arr?.0, m.song_end)
    }

    /// The song whose sections a queued jump names: the current catalog's when it plays on from there, else the one that
    /// plays.
    fn jump_song(&self, m: &Main, adopt: Option<usize>) -> Option<&CatalogSong> {
        self.song_in(m.song, m.retired.filter(|_| adopt.is_none()))
    }

    /// The span a loop or a repeat asks for; `not_found` for one past the song's end as it plays (CORE-API 11,
    /// 2026-11-30).
    fn span_to_repeat(&self, m: &Main, section: usize, block: Option<usize>) -> Result<(u64, u64), ErrorCode> {
        self.repeat_span(m, section, block).filter(|span| span.0 < m.song_end).ok_or(ErrorCode::NotFound)
    }

    /// The span a repeat, a loop or a vamp repeats: the block's with an arrangement, else the section's
    /// (CORE-API 11, 2026-11-30 player phase 5). Its pass ends with the item at the latest, also when a save moved the
    /// section's end past that.
    fn repeat_span(&self, m: &Main, section: usize, block: Option<usize>) -> Option<(u64, u64)> {
        if let (Some(arr), Some(block)) = (self.arr_of(m), block) {
            let b = arr.blocks().get(block)?;
            return Some((b.start, b.end));
        }
        let s = self.song_in(m.song, m.retired)?.timeline.sections().get(section)?;
        Some((s.start_sample, s.end_sample.min(m.end())))
    }

    /// Whole bars from arrangement position `from` to `to`, block by block on the song's own grid (CORE-API 11,
    /// 2026-11-30 player phase 5).
    fn arr_bars(&self, tl: &Timeline, arr: &ArrTimeline, from: u64, to: u64) -> i32 {
        let (Some((first, first_pos)), Some((last, last_pos))) = (arr.from_arr(from), arr.from_arr(to)) else {
            return 0;
        };
        let mut bars = 0;
        for i in first..=last {
            let Some(b) = arr.blocks().get(i) else { break };
            let start = if i == first { first_pos } else { b.start };
            let end = if i == last { last_pos } else { b.end };
            if end > start {
                bars += tl.bars_until(start, end).unwrap_or(0);
            }
        }
        bars
    }

    /// The arrangement position of the next line at or after arrangement position `cur`, block by block on the
    /// song's own grid, since a splice starts a new bar count (CORE-API 11, 2026-11-30 player phase 5). None when no
    /// block after it holds one: the item's last block has no line left.
    fn arr_line(&self, tl: &Timeline, arr: &ArrTimeline, cur: u64, grid: Grid) -> Option<u64> {
        let (first, at) = arr.from_arr(cur)?;
        for i in first..arr.blocks().len() {
            let b = arr.blocks().get(i)?;
            let from = if i == first { at } else { b.start };
            let Some(line) = tl.line_at_or_after(from, grid).filter(|line| *line <= b.end) else { continue };
            return Some(b.arr_start + (line - b.start));
        }
        None
    }

    /// The block a repeat, a loop or a vamp on `section` repeats while an arrangement plays: the first block of
    /// that section from the one that plays on, else the nearest earlier one.
    fn repeat_block(&self, m: &Main, section: usize) -> Option<usize> {
        self.arr_of(m)?.block_of_section(section, m.block())
    }

    /// Whole bars from song position `pos` to `at` while an arrangement plays: each block's part counted on the
    /// song's own grid, since a splice starts a new bar count (our reading; CORE-API 11, 2026-11-30 player phase 5).
    fn arr_bars_until(&self, m: &Main, tl: &Timeline, pos: u64, at: u64) -> Option<i32> {
        let arr = self.arr_of(m)?;
        let first = m.arr?.1.min(arr.blocks().len().saturating_sub(1));
        let last = arr.block_at(at).unwrap_or(first).max(first);
        let mut bars = 0;
        for i in first..=last {
            let b = arr.blocks().get(i)?;
            let from = if i == first { pos.max(b.start) } else { b.start };
            let to = if i == last { at.min(b.end) } else { b.end };
            if to > from {
                bars += tl.bars_until(from, to).unwrap_or(0);
            }
        }
        Some(bars)
    }

    /// The transition the playing item calls for: where it starts, the item that follows it and the position that
    /// item starts at (CORE-API 11, 2026-11-30). None when none is due: not playing, no transition row, no next
    /// item, a next song the catalog does not have, already held, or already running; none while the tracks fade out or a
    /// repeat holds the song; and none once its point has passed with no bar line left before the item's end.
    fn handover(&self) -> Option<TransitionDue> {
        let m = self.main?;
        if m.held || m.counting || !m.started || self.outgoing.is_some() {
            return None;
        }
        if m.gains.fade.is_some() || self.repeat_holds(&m) {
            return None;
        }
        let item = self.row(m.item?)?;
        if !item.transition.fades() {
            return None;
        }
        let ms = item.transition_ms.unwrap_or(TRANSITION_DEFAULT_MS);
        if !TRANSITION_MS.contains(&ms) {
            // A length the contract does not allow (a hand-written file): the row never transitions.
            return None;
        }
        // A queued stop (its line is at the item's end at the latest, inside the transition or before it) is a person's
        // decision and ends the song: nothing is handed over (CORE-API 11, 2026-12-01).
        if self.pending.is_some_and(|act| matches!(act.kind, ActKind::Stop)) {
            return None;
        }
        let tl = &self.song_in(m.song, m.retired)?.timeline;
        let len = ms_to_samples(ms as f64);
        // The playhead, the item's end, and the point the transition is due at: `transition_ms` before that end, moved
        // earlier to the outgoing song's bar line at or before it (no bar grid: at that point), never before the item's
        // first bar. An arrangement counts all three in its own time (CORE-API 11, 2026-11-30 player phase 5).
        let now = self.last_t;
        let (cur, item_end, due) = match self.arr_of(&m) {
            Some(arr) => {
                let (block, at) = arr.from_arr(arr.length().saturating_sub(len))?;
                let b = arr.blocks().get(block)?;
                let line = tl.line_at_or_before(at, Grid::Bar).unwrap_or(at).max(b.start);
                let due = b.arr_start + (line - b.start);
                (arr.arr_position(m.block(), m.pos(now)).unwrap_or(0), arr.length(), due)
            }
            None => {
                let point = m.end().saturating_sub(len);
                let start_pos = m.item.and_then(|i| self.item_start(i)).unwrap_or(0);
                let first_bar = tl.line_at_or_before(start_pos, Grid::Bar).unwrap_or(start_pos);
                let line = tl.line_at_or_before(point, Grid::Bar).unwrap_or(point);
                (m.pos(now), m.end(), line.max(first_bar))
            }
        };
        // Past that point (a repeat or a fade held it, a jump or a seek landed behind it) it starts at the next bar line
        // and is shortened to end with the item. A line the item started on or a landing fell on in the last block is
        // the one to start at still: here is the first time it can be taken.
        let from = cur.saturating_sub(self.block.min(now.saturating_sub(m.anchor.t)));
        let late = due < from;
        let line = match self.arr_of(&m) {
            _ if !late => due,
            Some(arr) => self.arr_line(tl, arr, from, Grid::Bar)?,
            None => tl.line_at_or_after(from, Grid::Bar)?,
        }
        .max(cur);
        // Less than a splice before the end is no line left: the crossfade would cut the song there.
        if line.saturating_add(self.splice_len) > item_end {
            return None;
        }
        let at = now.saturating_add(line - cur);
        let ends = now.saturating_add(item_end - cur);
        let end = match at.saturating_add(len) {
            _ if item.transition == Transition::Overlap => ends,
            // Less than `transition_ms` left of the item: the fade is as long as what the item has left and its shape
            // completes at that end, so no audio of an arrangement plays past it (CORE-API 11, 2026-11-30 player phase
            // 5). Only an item shorter than its transition lets the incoming song rise on alone.
            end if late || m.arr.is_some() => end.min(ends),
            end => end,
        };
        let target = self.next_item_after(m)?;
        let song = self.item_song(target)?;
        let start = self.item_start(target)?;
        Some(TransitionDue { at, end, item: target, song, start, ms, kind: item.transition })
    }

    /// The `transport.go_next` press in the queue, as the transition it asks for (CORE-API 11, 2026-12-01): the audio
    /// thread answers it from its page pool exactly as an auto transition, so a press never starts a silent song.
    fn press(&self) -> Option<TransitionDue> {
        let Act { kind: ActKind::GoNext { ms }, at, .. } = self.pending? else { return None };
        let m = self.main?;
        let item = self.next_item_after(m)?;
        let song = self.item_song(item)?;
        let start = self.item_start(item)?;
        let at = match at {
            At::Time(x) => x,
            At::Pos(p) => m.time_of(self.act_pos(&m, p, m.pos(self.last_t))),
        };
        // No audio of an arrangement plays past its end: the fade completes there, as an auto transition's.
        let item_end = self.arr_of(&m).map_or(u64::MAX, |arr| {
            let cur = arr.arr_position(m.block(), m.pos(self.last_t)).unwrap_or(0);
            self.last_t.saturating_add(arr.length().saturating_sub(cur))
        });
        let end = at.saturating_add(ms_to_samples(ms as f64)).min(item_end);
        Some(TransitionDue { at, end, item, song, start, ms, kind: Transition::Crossfade })
    }

    /// The transition a decision calls for: a press or an auto transition, whichever starts first, and whether it is a
    /// press (CORE-API 11, 2026-12-01).
    fn due(&self) -> Option<(TransitionDue, bool)> {
        match (self.handover(), self.press()) {
            (Some(auto), Some(press)) if press.at < auto.at => Some((press, true)),
            (Some(auto), _) => Some((auto, false)),
            (None, press) => press.map(|p| (p, true)),
        }
    }

    /// The transition this machine has due before engine time `until` (CORE-API 11, 2026-11-30): the audio thread
    /// asks in the block it starts in, then answers `decide_transition`.
    pub fn transition_due(&self, until: u64) -> Option<TransitionDue> {
        let (due, _) = self.due()?;
        (due.at < until).then_some(due)
    }

    /// The audio thread's answer for the transition `transition_due` named: `go` starts it where it was due, `!go`
    /// holds an auto transition (the item plays to its end and the next one starts as `auto_next`) and keeps a
    /// `transport.go_next` press in the queue for the next bar line. Both machines take the same answer at the same
    /// sample (CORE-API 11, 2026-11-30, 2026-12-01). True when a transition started.
    pub fn decide_transition(&mut self, go: bool, at: u64) -> bool {
        self.last_t = self.last_t.max(at);
        let Some((due, press)) = self.due() else { return false };
        if !go {
            if press {
                self.retry_press();
            } else if let Some(m) = self.main.as_mut() {
                m.held = true;
            }
            return false;
        }
        self.begin_transition(&due, at);
        true
    }

    /// The start that may begin before engine time `until` (CORE-API 11, 2026-11-30): the one that waits for its audio,
    /// the one the click waits for, or what follows the playing item, when anything at all happens to that item before
    /// then. The audio thread asks in every block, after the transition's decision, and answers `decide_start` when the
    /// start's first second is in its page pool. A start without that answer waits.
    pub fn start_due(&self, until: u64) -> Option<StartDue> {
        let (song, item, section, _) = match (self.main, self.launch) {
            // A stop accepted in this block ends the wait: nothing begins before it.
            (Some(m), _) if m.wait.is_some() => {
                return self.pending.is_none().then_some(StartDue { song: m.song, start: m.anchor.pos });
            }
            (Some(m), _) => {
                self.next_event(self.last_t).filter(|(time, _)| *time < until)?;
                self.follower(&m)?
            }
            (None, launch) => launch.filter(|l| l.at < until)?.armed,
        };
        Some(StartDue { song, start: self.start_at(song, item, section) })
    }

    /// The audio thread's answer for the start `start_due` named: its audio is loaded, so it begins in the block at
    /// engine time `at`, where it is due or where that block starts. Both machines take it at the same sample (CORE-API
    /// 11, 2026-11-30).
    pub fn decide_start(&mut self, at: u64) {
        self.last_t = self.last_t.max(at);
        self.go = self.start_due(u64::MAX);
    }

    /// A `transport.go_next` press the page pool refused: the entry stays in the queue for the item's next bar line
    /// (the arrangement's own bar grid while one plays); past the item's end there is none left, so the item plays to
    /// its end and starts the next one as `auto_next` (CORE-API 11, 2026-12-01).
    fn retry_press(&mut self) {
        let (Some(song), Some(m)) = (self.main_song(), self.main) else { return };
        let Some(act) = self.pending else { return };
        let Some(tried) = self.act_time(&m, &act, self.last_t) else { return };
        let tl = &song.timeline;
        let next = match self.arr_of(&m) {
            Some(arr) => {
                let cur = arr.arr_position(m.block(), m.pos(self.last_t)).unwrap_or(0);
                let cur = cur.saturating_add(tried.saturating_sub(self.last_t));
                // An arrangement's bar grid is not the song's, so the sample is worked out here (CORE-API 11,
                // 2026-12-01).
                self.arr_line(tl, arr, cur.saturating_add(1), Grid::Bar)
                    .filter(|line| *line < arr.length())
                    .map(|line| At::Time(tried.saturating_add(line - cur)))
            }
            None => {
                let pos = m.pos(tried);
                let next = |pos: u64| tl.line_at_or_after(pos.saturating_add(1), Grid::Bar);
                match self.repeat_end(&m, pos).filter(|(r, end)| !r.exiting && *end == pos) {
                    // Tried where a pass ends: from there the pass plays from its start again.
                    Some((r, _)) => self.repeat_span(&m, r.section, r.block).and_then(|(start, _)| {
                        next(start).map(|line| At::Time(tried.saturating_add(line - start)))
                    }),
                    None => next(pos).filter(|line| *line < m.end()).map(At::Pos),
                }
            }
        };
        match next {
            Some(at) => self.pending = Some(Act { at, ..act }),
            None => {
                self.pending = None;
                if let Some(m) = self.main.as_mut() {
                    m.held = true;
                }
            }
        }
    }

    /// Hands the song over: the old one plays on as the outgoing one, and `due`'s item starts as the main one, with
    /// no count-in (CORE-API 11, 2026-11-30).
    fn begin_transition(&mut self, due: &TransitionDue, at: u64) {
        let Some(m) = self.main.take() else { return };
        self.outgoing = Some(Outgoing {
            song: m.song,
            retired: m.retired,
            anchor: m.anchor,
            gains: m.gains,
            kind: due.kind,
            t0: due.at,
            end: due.end,
            song_end: m.song_end,
            arr: m.arr,
            rise: m.transition,
        });
        // The old side of a splice it has just made goes with it.
        for tail in self.tails.iter_mut().filter(|tail| tail.of == TailOf::Main) {
            tail.of = TailOf::Outgoing;
        }
        self.start_main(due.at, due.song, Some(due.item), due.start, 0);
        if let Some(m) = self.main.as_mut() {
            // Its group buses rise over the transition; its click and guide buses play from its start, with the
            // usual 5 ms splice fade (CORE-API 11, 2026-11-30).
            m.gains.fade_in = Some(due.at);
            m.transition = Some(TransIn { kind: due.kind, t0: due.at, t1: due.end });
        }
        // The item that starts is the current one; the queued next item is spent when it is that one, and a press
        // or a jump queued on the outgoing song goes with it: that entry leaves the queue and the change is pushed
        // (`start_main` drops it; CORE-API 11, 2026-12-01).
        self.sel = Some(due.item);
        if self.next.is_some_and(|n| n.item == due.item) {
            self.next = None;
        }
        self.last_t = self.last_t.max(at);
    }

    /// Where the outgoing song's audio ends: its transition's end, or its own song's end, whichever is first. An
    /// arrangement's end is its transition's `end` already: its blocks need not end at the song's own last sample
    /// (CORE-API 11, 2026-11-30 player phase 5).
    fn out_end(&self, o: &Outgoing) -> u64 {
        if o.arr.is_some() {
            return o.end;
        }
        o.end.min(o.anchor.time_of(o.song_end))
    }

    /// The block the outgoing song plays and the one that follows it, when its arrangement has both.
    fn out_blocks(&self, o: &Outgoing) -> Option<(&ArrBlock, &ArrBlock)> {
        let (arr, block) = o.arr?;
        let blocks = self.song_in(o.song, o.retired)?.arrangements.get(arr)?.blocks();
        Some((blocks.get(block)?, blocks.get(block + 1)?))
    }

    /// Lets go of the retired catalog once nothing plays from it (to `take_released`; never freed here).
    fn free_retired(&mut self) {
        let used = self.main.is_some_and(|m| m.retired.is_some())
            || self.outgoing.is_some_and(|o| o.retired.is_some())
            || self.out_tail.is_some_and(|t| t.retired.is_some())
            || self.tails.iter().any(|t| t.retired.is_some());
        if !used && self.released.is_none() {
            self.released = self.retired.take();
        }
    }

    /// The plan for the engine block `block_start .. block_start + frames`; advances the machine past it. Blocks
    /// must be rendered in order without gaps.
    pub fn render(&mut self, block_start: u64, frames: u32) -> RenderPlan {
        let mut plan = RenderPlan::default();
        let end = block_start.saturating_add(frames as u64);
        // The cue of the bar before an accepted landing, before the block's own events consume it (CORE-API 11,
        // 2026-11-30 player phase 5).
        self.emit_cues(block_start, frames, &mut plan);
        if std::mem::take(&mut self.dropped) {
            plan.mark(0, TransportEvent::Stopped);
            plan.mark(0, TransportEvent::Changed);
        }
        // A start that waits begins here when its audio is loaded.
        self.put_off(block_start);
        if self.go.is_some() {
            self.begin_start(block_start, 0, &mut plan);
        }
        let mut t = block_start;
        let mut steps = 0;
        while t < end {
            while let Some((te, ev)) = self.next_event(t) {
                if te > t || steps >= MAX_STEPS {
                    break;
                }
                steps += 1;
                self.handle(ev, t, (t - block_start) as u32, &mut plan);
            }
            let te = match self.next_event(t) {
                Some((te, _)) if te > t && te < end => te,
                _ => end,
            };
            self.emit(t, te, block_start, &mut plan);
            t = te;
        }
        self.put_off(end);
        // A start due in this block waits: the desk hears of it at once.
        if self.main.and_then(|m| m.wait).is_some_and(|w| (block_start..end).contains(&w.due)) {
            plan.mark(frames - 1, TransportEvent::Changed);
        }
        self.go = None;
        self.last_t = self.last_t.max(end);
        plan
    }

    /// The earliest event, at or after `t` for events tied to a song position, overdue ones included otherwise.
    fn next_event(&self, t: u64) -> Option<(u64, Ev)> {
        let mut best: Option<(u64, Ev)> = None;
        let mut consider = |time: u64, ev: Ev| {
            if best.is_none_or(|b| (time, ev) < b) {
                best = Some((time, ev));
            }
        };
        for (i, tail) in self.tails.iter().enumerate() {
            consider(tail.t0 + tail.len, Ev::TailEnd(i));
        }
        if let Some(tail) = self.out_tail {
            consider(tail.t0 + tail.len, Ev::TailEndOut);
        }
        if let Some(o) = self.outgoing {
            consider(self.out_end(&o), Ev::OutEnd);
            if let Some(f) = o.gains.fade_in {
                consider(f + self.splice_len, Ev::OutFadeInEnd);
            }
            if let Some((block, _)) = self.out_blocks(&o) {
                consider(o.anchor.time_of(block.end), Ev::OutBlockEnd);
            }
        }
        // Only the click may run without a song: its start waits for its next bar line and its stop for that line or
        // for now (CORE-API 11, 2026-11-30 player phase 3).
        if let Some(l) = self.launch {
            consider(l.at, Ev::Launch);
        }
        if self.click.is_some() {
            if let Some(Act { at: At::Time(x), .. }) = self.pending {
                consider(x, Ev::Act);
            }
        }
        let Some(m) = self.main else { return best };
        if let Some(w) = m.wait {
            // Nothing of it has begun: a stop ends it, else it begins when its 3 s are over (CORE-API 11, 2026-11-30).
            match self.pending {
                Some(Act { at: At::Time(x), .. }) => consider(x, Ev::Act),
                _ => consider(w.due.saturating_add(START_WAIT), Ev::StartLate),
            }
            return best;
        }
        if let Some(f) = m.gains.fade_in {
            consider(f + self.splice_len, Ev::FadeInEnd);
        }
        if let Some(f) = m.gains.fade {
            consider(f.t0 + f.len, Ev::FadeOutEnd);
        }
        if let Some(u) = m.gains.unfade {
            consider(u.t0 + u.len, Ev::UnfadeEnd);
        }
        if m.counting {
            consider(m.play_t + m.count_in.lead_in, Ev::Downbeat);
        }
        // A `transport.go_next` press is not an `Ev::Act`: `transition_due` answers it (CORE-API 11, 2026-12-01).
        let queued = self.pending.filter(|a| !matches!(a.kind, ActKind::GoNext { .. }));
        if !m.started {
            consider(m.anchor.t, Ev::StemsStart);
            if let Some(Act { at: At::Time(x), .. }) = queued {
                consider(x, Ev::Act);
            }
            return best;
        }
        // With an arrangement the last block's end is not a song position ahead of the playhead, so the item ends
        // with the block that played reaching its own end (`Ev::BlockEnd`; CORE-API 11, 2026-11-30 player phase 5).
        match self.block_of(&m) {
            Some(b) => consider(m.time_of(b.end), Ev::BlockEnd),
            None => consider(m.time_of(m.end()), Ev::SongEnd),
        }
        if let Some(time) = queued.and_then(|act| self.act_time(&m, &act, t)) {
            consider(time, Ev::Act);
        }
        if let Some((r, end)) = self.repeat_end(&m, m.pos(t)) {
            consider(m.time_of(end), if r.exiting { Ev::VampExit } else { Ev::Repeat });
        }
        best
    }

    fn handle(&mut self, ev: Ev, t: u64, frame: u32, plan: &mut RenderPlan) {
        match ev {
            Ev::TailEnd(i) => {
                if i < self.tails.len() {
                    let tail = self.tails.remove(i);
                    if tail.stop {
                        plan.mark(frame, TransportEvent::Stopped);
                        plan.mark(frame, TransportEvent::Changed);
                    }
                }
            }
            Ev::TailEndOut => {
                self.out_tail = None;
                plan.mark(frame, TransportEvent::Changed);
            }
            Ev::OutEnd => {
                // A crossfade reached silence; an overlap's outgoing song plays at full level to its end and then
                // ramps out over 5 ms (CORE-API 11, 2026-11-30).
                self.let_outgoing_go(t, self.splice_len);
                // The incoming song keeps rising until its transition's own end, also when the outgoing song ran
                // out first (a transition longer than that song): its gain never steps.
                if let Some(m) = self.main.as_mut() {
                    if m.transition.is_some_and(|tr| t >= tr.t1) {
                        m.transition = None;
                    }
                }
                plan.mark(frame, TransportEvent::Changed);
            }
            Ev::OutFadeInEnd => {
                if let Some(o) = self.outgoing.as_mut() {
                    o.gains.fade_in = None;
                }
            }
            Ev::OutBlockEnd => self.out_block_end(t),
            Ev::FadeInEnd => {
                if let Some(m) = self.main.as_mut() {
                    m.gains.fade_in = None;
                }
            }
            Ev::StartLate => {
                if let Some(m) = self.main {
                    plan.mark(frame, TransportEvent::StartLate { song: m.song });
                }
                self.begin_start(t, frame, plan);
            }
            Ev::StemsStart => {
                if let Some(m) = self.main.as_mut() {
                    m.started = true;
                    let setlist_index = m.item.map(|(_, i)| i);
                    plan.mark(frame, TransportEvent::SongStart { song: m.song, setlist_index });
                    plan.mark(frame, TransportEvent::Changed);
                }
            }
            Ev::Downbeat => {
                if let Some(m) = self.main.as_mut() {
                    m.counting = false;
                    plan.mark(frame, TransportEvent::Changed);
                }
            }
            Ev::Launch => {
                let Some(l) = self.launch.take() else { return };
                // The click's grid ends on this bar line: the new song's count-in clicks replace it from here, or the
                // song itself starts here when it has no count-in (CORE-API 11, 2026-11-30 player phase 3).
                self.click = None;
                self.pending = None;
                self.start(t, l.armed);
                if l.armed.1.is_some_and(|item| self.next.is_some_and(|n| n.item == item)) {
                    self.next = None;
                }
                plan.mark(frame, TransportEvent::Changed);
            }
            Ev::Act => match self.pending.take() {
                Some(Act { kind: ActKind::Stop, .. }) => self.stop(t, frame, plan),
                Some(Act { kind: ActKind::Jump { pos, block, section, adopt }, .. }) => {
                    // A jump to another section (or another block) ends the repeat (CORE-API 11, 2026-11-30).
                    if self.repeat.is_some_and(|r| r.section != section || (r.block.is_some() && r.block != block))
                    {
                        self.repeat = None;
                    }
                    // A jump that read the current catalog's arrangement plays on from it (CORE-API 11,
                    // 2026-11-30 player phase 5).
                    if let (Some(index), Some(m)) = (adopt, self.main.as_mut()) {
                        // Off an edited arrangement the repeat's block index means nothing any more.
                        if m.retired.take().is_some() {
                            self.repeat = None;
                        }
                        m.arr = Some((index, m.block()));
                    }
                    match pos {
                        Some(target) => self.splice_at(target, block, t, frame, plan),
                        None => self.splice_to(section, t, frame, plan),
                    }
                }
                Some(Act { kind: ActKind::Seek { pos, block }, .. }) => self.splice_at(pos, block, t, frame, plan),
                Some(Act { kind: ActKind::GoNext { .. }, .. }) => {
                    // A press is answered by `transition_due` / `decide_transition`, never here: it goes through the
                    // page pool like an auto transition (CORE-API 11, 2026-12-01).
                }
                None => {}
            },
            Ev::FadeOutEnd => self.stop(t, frame, plan),
            Ev::UnfadeEnd => {
                if let Some(m) = self.main.as_mut() {
                    m.gains.unfade = None;
                }
                plan.mark(frame, TransportEvent::Changed);
            }
            Ev::Repeat => {
                let Some(mut r) = self.repeat else { return };
                // The next pass begins: `passes` counts them, 1 in the first (CORE-API 11, 2026-11-30).
                r.passes = r.passes.saturating_add(1);
                if let Some(left) = r.remaining.as_mut() {
                    *left = left.saturating_sub(1);
                    if *left == 0 {
                        r.exiting = true;
                    }
                }
                self.repeat = Some(r);
                // A repeat starts its pass at the block's start with an arrangement, else the section's
                // (CORE-API 11, 2026-11-30 player phase 5).
                match self.main.and_then(|m| self.repeat_span(&m, r.section, r.block)) {
                    Some((start, _)) => self.splice_at(start, r.block, t, frame, plan),
                    None => self.splice_to(r.section, t, frame, plan),
                }
            }
            Ev::BlockEnd => self.block_end(t, frame, plan),
            Ev::VampExit => {
                self.repeat = None;
                plan.mark(frame, TransportEvent::Changed);
            }
            Ev::SongEnd => self.song_end(t, frame, plan),
        }
    }

    /// The block that played reached its end (CORE-API 11, 2026-11-30 player phase 5): a block that follows it
    /// exactly plays on (only the block index moves), any other is spliced on the line, and after the last block the
    /// item ends.
    fn block_end(&mut self, t: u64, frame: u32, plan: &mut RenderPlan) {
        let Some(m) = self.main else { return };
        let Some((arr, block)) = m.arr else { return };
        let Some(arr_tl) = self.arr_of(&m) else { return };
        let Some(cur) = arr_tl.blocks().get(block) else { return };
        let Some(next) = arr_tl.blocks().get(block + 1) else {
            self.song_end(t, frame, plan);
            return;
        };
        let (start, splice) = (next.start, next.start != cur.end);
        if let Some(m) = self.main.as_mut() {
            m.arr = Some((arr, block + 1));
        }
        if splice {
            self.splice_at(start, Some(block + 1), t, frame, plan);
        } else {
            plan.mark(frame, TransportEvent::Changed);
        }
    }

    /// Splices the main play to the start of `section` at engine time `t` (5 ms equal-power crossfade).
    fn splice_to(&mut self, section: usize, t: u64, frame: u32, plan: &mut RenderPlan) {
        let Some(target) = self.main_song().and_then(|s| s.timeline.sections().get(section)).map(|s| s.start_sample)
        else {
            return;
        };
        self.splice_at(target, None, t, frame, plan);
    }

    /// Splices the main play to song position `target` at engine time `t` (`transport.seek`; 5 ms equal-power), in
    /// `block` of the arrangement when one plays (CORE-API 11, 2026-11-30 player phase 5).
    fn splice_at(&mut self, target: u64, block: Option<usize>, t: u64, frame: u32, plan: &mut RenderPlan) {
        let Some(m) = self.main.as_mut() else { return };
        let tail = Tail::splice(m.song, m.retired, TailOf::Main, &m.gains, t, m.pos(t), self.splice_len);
        m.anchor = Anchor { t, pos: target };
        m.gains.fade_in = Some(t);
        if let (Some((arr, _)), Some(block)) = (m.arr, block) {
            m.arr = Some((arr, block));
        }
        self.push_tail(tail);
        plan.mark(frame, TransportEvent::Changed);
    }

    /// The block the outgoing song played reached its end: the next one plays on, or is spliced on the line, as the main
    /// song's does (CORE-API 11, 2026-11-30).
    fn out_block_end(&mut self, t: u64) {
        let Some(mut o) = self.outgoing else { return };
        let Some((start, end)) = self.out_blocks(&o).map(|(block, next)| (next.start, block.end)) else { return };
        o.arr = o.arr.map(|(arr, block)| (arr, block + 1));
        if start != end {
            let pos = o.anchor.pos(t);
            self.push_tail(Tail::splice(o.song, o.retired, TailOf::Outgoing, &o.gains, t, pos, self.splice_len));
            o.anchor = Anchor { t, pos: start };
            o.gains.fade_in = Some(t);
        }
        self.outgoing = Some(o);
    }

    fn push_tail(&mut self, tail: Tail) {
        if tail.len == 0 {
            return;
        }
        if self.tails.is_full() {
            self.tails.remove(0);
        }
        self.tails.push(tail);
    }

    /// The song its tails belong to is let go: they play out at the gain it had, its click at that part of it.
    fn let_tails_go(&mut self, of: TailOf, level: f32, share: f32, click: f32) {
        for tail in self.tails.iter_mut().filter(|tail| tail.of == of) {
            tail.of = TailOf::Nothing { level, share };
            tail.click = click;
        }
    }

    /// Lets the main song's tails go as it stops or ends at engine time `t`.
    fn let_main_tails_go(&mut self, m: &Main, t: u64) {
        self.let_tails_go(TailOf::Main, m.level(t), m.transition_gain(t), 1.0);
    }

    /// Ramps the outgoing song of a transition out over 50 ms from the gain it plays at, and lets it go: a stop (in
    /// any form), or a `click_on` item ending, which ends the tracks as a stop does.
    fn end_outgoing(&mut self, t: u64) {
        self.let_outgoing_go(t, self.ramp_len);
    }

    /// Lets the outgoing song go with a ramp of `len` frames from the gain it plays at, in its own slot, so it never
    /// evicts a splice's tail. Its click and guide are silent 50 ms into the transition and stay so.
    fn let_outgoing_go(&mut self, t: u64, len: u64) {
        let Some(o) = self.outgoing.take() else { return };
        let (share, click) = (o.transition_gain(t), o.click_share(t, self.ramp_len));
        self.let_tails_go(TailOf::Outgoing, o.gains.level(t), share, click);
        let own = o.gains.gain(t, self.splice_len);
        if own * share.max(click) > 1e-3 {
            let tail = Tail::ramp(o.song, o.retired, t, o.anchor.pos(t), own as f64, len);
            self.out_tail = Some(Tail { of: TailOf::Nothing { level: 1.0, share }, click, ..tail });
        }
    }

    /// The main song's ramp to silence over `len` frames at engine time `t`, from its own gain (a fade out, an unfade, a
    /// splice fade-in). The transition's share stays beside it on the group buses only: its click and guide play at full
    /// level in a transition, and ramp from there (CORE-API 11, 2026-11-30).
    fn main_ramp(&self, m: &Main, t: u64, len: u64) -> Tail {
        let tail = Tail::ramp(m.song, m.retired, t, m.pos(t), m.gain(t, self.splice_len) as f64, len);
        Tail { of: TailOf::Nothing { level: 1.0, share: m.transition_gain(t) }, ..tail }
    }

    /// Stops at engine time `t`: a 50 ms ramp from where the audio is, then `Stopped`. Both songs of a transition
    /// end together (CORE-API 11, 2026-11-30). While only the click runs, the stop ends it here: a click has no level
    /// to ramp (CORE-API 11, 2026-11-30 player phase 3).
    fn stop(&mut self, t: u64, frame: u32, plan: &mut RenderPlan) {
        let Some(m) = self.main.take() else {
            if self.click.take().is_none() {
                return;
            }
            self.pending = None;
            self.launch = None;
            plan.mark(frame, TransportEvent::Stopped);
            plan.mark(frame, TransportEvent::Changed);
            return;
        };
        self.clear_play();
        self.end_outgoing(t);
        self.let_main_tails_go(&m, t);
        let mut stopped_now = true;
        if m.started {
            let tail = Tail { stop: true, ..self.main_ramp(&m, t, self.ramp_len) };
            if tail.len > 0 {
                self.push_tail(tail);
                stopped_now = false;
            }
        }
        if stopped_now {
            plan.mark(frame, TransportEvent::Stopped);
        }
        plan.mark(frame, TransportEvent::Changed);
    }

    /// The song reached its end: start the next item (`auto_next`, a transition that could not start, or one whose
    /// next item could not be loaded) or stop.
    fn song_end(&mut self, t: u64, frame: u32, plan: &mut RenderPlan) {
        // A running fade ends in a stop, also when the item's end comes first (CORE-API 11, 2026-11-30).
        if self.main.is_some_and(|m| m.gains.fade.is_some()) {
            return self.stop(t, frame, plan);
        }
        let Some(m) = self.main else { return };
        // The song position it ended at.
        let end = self.item_end(&m);
        self.main = None;
        self.let_main_tails_go(&m, t);
        // An item that ends before its audio does (its `end_section`, its last block) ramps out over 5 ms from there, as
        // an overlap's outgoing song does.
        if m.pos(t) < m.song_end {
            self.push_tail(self.main_ramp(&m, t, self.splice_len));
        }
        self.pending = None;
        self.repeat = None;
        // An outgoing song of a running transition is left alone here: it finishes its own shape (a crossfade keeps
        // falling, an overlap plays to its item's end), also under a third item (CORE-API 11, 2026-12-01).
        let transition = m.item.and_then(|i| self.row(i)).map_or(Transition::Stop, |item| item.transition);
        let follower = self.follower(&m);
        let next = self.next_item_after(m);
        self.next = None;
        if let Some(n) = next {
            self.sel = Some(n);
            self.cued = None;
        }
        if transition == Transition::ClickOn {
            // The tracks end here (the outgoing song of a transition as for a stop), and the click goes on from the grid
            // the song left (CORE-API 11, 2026-11-30 player phase 3): the ready item waits for play.
            self.end_outgoing(t);
            let grid = self.song_in(m.song, m.retired).map(|song| {
                let tl = &song.timeline;
                // The first click after the end is on the next beat line of the song's grid (on it, when the song
                // ended exactly on one); the click counts on from that beat's bar and beat.
                let beat = tl.line_past_end(end, Grid::Beat);
                let tempo = tl.tempo_at(end);
                (t.saturating_add(beat.saturating_sub(end)), tl.bar_beat(beat), tempo.bpm, tempo.ts.num())
            });
            if let Some((at, bb, bpm, beats)) = grid {
                self.click = Some(Click { t0: at, next: 0, first_bar: bb.bar, first_beat: bb.beat, bpm, beats });
            }
            self.launch = None;
            plan.mark(frame, TransportEvent::Stopped);
            plan.mark(frame, TransportEvent::Changed);
            return;
        }
        // A `crossfade` or `overlap` row that ends here had no bar line left to start its transition on, or an outgoing
        // song or the page pool kept it from starting: the next item follows, as `auto_next` (CORE-API 11, 2026-11-30).
        if let Some(armed) = follower {
            self.start(t, armed);
            if self.main.is_some() {
                plan.mark(frame, TransportEvent::Changed);
                return;
            }
        }
        plan.mark(frame, TransportEvent::Stopped);
        plan.mark(frame, TransportEvent::Changed);
    }

    /// The gains a tail plays at over engine time `a .. b`: its song's while that plays, else those it kept.
    fn tail_gain(&self, tail: &Tail, a: u64, b: u64) -> TailGain {
        match (tail.of, self.main, self.outgoing) {
            (TailOf::Main, Some(m), _) => TailGain {
                level: (m.level(a), m.level(b)),
                share: (m.transition_gain(a), m.transition_gain(b)),
                click: (1.0, 1.0),
            },
            (TailOf::Outgoing, _, Some(o)) => TailGain {
                level: (o.gains.level(a), o.gains.level(b)),
                share: (o.transition_gain(a), o.transition_gain(b)),
                click: (o.click_share(a, self.ramp_len), o.click_share(b, self.ramp_len)),
            },
            (TailOf::Nothing { level, share }, ..) => {
                TailGain { level: (level, level), share: (share, share), click: (tail.click, tail.click) }
            }
            // Its song went without letting it go (a catalog that has no entry for it): it plays out.
            _ => TailGain { level: (1.0, 1.0), share: (1.0, 1.0), click: (1.0, 1.0) },
        }
    }

    /// Adds the runs, clicks and section markers of engine time `a .. b` (no event inside).
    fn emit(&mut self, a: u64, b: u64, block_start: u64, plan: &mut RenderPlan) {
        let frame = (a - block_start) as u32;
        let len = (b - a) as u32;
        // The click on its own (CORE-API 11, 2026-11-30 player phase 3): one hit per beat of its grid, into the same
        // buffer the count-in uses. It never overlaps a song's own click: a launch ends it on the bar line, before
        // the new song's count-in starts there.
        if let Some(mut c) = self.click {
            while c.time_of(c.next) < b {
                let at = c.time_of(c.next);
                if at >= a {
                    let _ = plan.clicks.try_push(ClickHit {
                        frame: (at - block_start) as u32,
                        accent: c.accent(c.next),
                    });
                }
                c.next += 1;
            }
            self.click = Some(c);
        }
        for tail in self.tails.iter().chain(&self.out_tail) {
            plan.push_run(tail.run(a, b, frame, self.tail_gain(tail, a, b)));
        }
        // The old song of a transition: its group buses fall (equal power) or play at full level to its end, and its
        // click and guide buses ramp to silence over 50 ms from the transition's start (CORE-API 11, 2026-11-30).
        if let Some(o) = self.outgoing {
            let end = self.out_end(&o).min(b);
            if end > a {
                let run_len = (end - a) as u32;
                let fade = o.gains.fade(a, end, self.splice_len);
                // The click's own ramp and the splice's fade-in, when one runs, as one shape.
                let click = |t: u64| 1.0 - o.click_share(t, self.ramp_len) * o.gains.shape(t, self.splice_len);
                plan.push_run(StemRun {
                    song: o.song,
                    frame,
                    len: run_len,
                    position: o.anchor.pos(a),
                    fade,
                    click: Fade::RampOut { from: click(a), to: click(end) },
                    level: (o.gains.level(a), o.gains.level(end)),
                    transition: (o.transition_gain(a), o.transition_gain(end)),
                });
            }
        }
        let Some(mut m) = self.main else { return };
        while m.wait.is_none() && m.next_click < m.count_in.clicks {
            let at = m.play_t + m.count_in.click_at(m.next_click);
            if at >= b {
                break;
            }
            if at >= a {
                let _ = plan.clicks.try_push(ClickHit {
                    frame: (at - block_start) as u32,
                    accent: m.count_in.accent(m.next_click),
                });
            }
            m.next_click += 1;
        }
        if m.started && a >= m.anchor.t {
            let position = m.pos(a);
            // The shapes of the run, and the song's own gain beside them: a fade out or an unfade runs on the song,
            // not on one position, so a splice's two sides carry the same gain (CORE-API 11, 2026-11-30). The click
            // and guide buses follow the splice only: a transition never fades them.
            let fade = m.gains.fade(a, b, self.splice_len);
            let level = (m.level(a), m.level(b));
            let transition = (m.transition_gain(a), m.transition_gain(b));
            plan.main = Some(m.song);
            plan.push_run(StemRun { song: m.song, frame, len, position, fade, click: fade, level, transition });
            if let Some(song) = self.song_in(m.song, m.retired) {
                let end = position + len as u64;
                for (i, s) in song.timeline.sections().iter().enumerate() {
                    if s.start_sample >= position && s.start_sample < end {
                        let at = frame + (s.start_sample - position) as u32;
                        plan.mark(at, TransportEvent::SectionStart { song: m.song, index: i as u32 });
                    }
                }
            }
        }
        self.main = Some(m);
    }

    /// The `transport` push as of the last rendered block (allocates; call it off the hot path, 4 times a second).
    pub fn info(&self) -> TransportInfo {
        let t = self.last_t;
        let setlist_id = |item: Option<(usize, u32)>| item.and_then(|(s, _)| self.setlist_at(s)).map(|s| s.id.clone());
        let item_id = |item: Option<(usize, u32)>| item.and_then(|i| self.row(i)).map(|row| row.id.clone());
        let mut info = TransportInfo { by: self.by.map(|b| b.to_string()), ..TransportInfo::default() };
        match (self.main, self.main_song()) {
            (Some(m), Some(song)) => {
                let tl = &song.timeline;
                let pos = m.pos(t);
                info.state = if m.counting {
                    TransportState::CountIn
                } else {
                    match self.repeat {
                        Some(r) if r.vamp => TransportState::Vamping,
                        Some(_) => TransportState::Looping,
                        None => TransportState::Playing,
                    }
                };
                info.song_id = Some(song.song.id.clone());
                info.setlist_id = setlist_id(m.item.or(self.sel));
                info.index = m.item.map(|(_, i)| i);
                info.item_id = item_id(m.item);
                self.locate(&mut info, tl, pos);
                self.arr_view(&mut info, song, m.arr, pos);
                info.pending = self.pending_view(&m, tl, pos);
                info.queue = self.queue_view(&m, song, pos);
                info.repeat = self.repeat_view(tl);
                info.transition = self.transition_view(t);
                // Not yet in the block it is due in, which may begin it.
                info.waiting = m.wait.is_some_and(|w| w.due < t);
            }
            _ => {
                info.transition = self.transition_view(t);
                info.setlist_id = setlist_id(self.sel);
                info.index = self.sel.map(|(_, i)| i);
                info.item_id = item_id(self.sel);
                if let Ok((key, item, section, _)) = self.armed() {
                    if let Some(song) = self.song_in(key, None) {
                        info.song_id = Some(song.song.id.clone());
                        let start = self.start_at(key, item, section);
                        self.locate(&mut info, &song.timeline, start);
                        // The ready item's arrangement shows where play would take it (CORE-API 11, 2026-11-30
                        // player phase 5).
                        self.arr_view(&mut info, song, self.arr_for(key, item, start), start);
                    }
                }
                self.click_view(&mut info, t);
            }
        }
        info
    }

    /// The `transport` push while only the click runs (CORE-API 11, 2026-11-30 player phase 3): its tempo and bar
    /// length, its own bar and beat, and the queue of its start (or stop). The ready item's song, position and section
    /// are the ones this push carries too: it is what play starts.
    fn click_view(&self, info: &mut TransportInfo, t: u64) {
        let Some(c) = self.click else { return };
        info.state = TransportState::Click;
        info.click = Some(ClickInfo { bpm: c.bpm, beats: c.beats });
        let (bar, beat) = c.bar_beat(c.index_at(t));
        info.bar = bar;
        info.beat = beat;
        let mut view: Vec<(u64, QueueEntry)> = Vec::new();
        if let Some((item, it)) = self.click_item() {
            // The item play starts, loaded before the bar line (CORE-API 11, 2026-11-30).
            info.pending = Some(Pending::NextItem {
                index: item.1,
                item_id: it.id.clone(),
                song_id: it.song_id.clone(),
            });
            if let Some(l) = self.launch {
                let entry = QueueEntry::NextItem {
                    id: l.entry.id,
                    by: l.entry.by.map(|b| b.to_string()),
                    bars_left: Some(c.bars_until(t, l.at)),
                    index: item.1,
                    item_id: it.id.clone(),
                    song_id: it.song_id.clone(),
                };
                view.push((l.at, entry));
            }
        }
        if let Some(act) = self.pending.filter(|a| a.entry.id != 0) {
            if let At::Time(at) = act.at {
                let entry = QueueEntry::Stop {
                    id: act.entry.id,
                    by: act.entry.by.map(|b| b.to_string()),
                    bars_left: Some(c.bars_until(t, at)),
                    at_sample: 0,
                };
                view.push((at, entry));
            }
        }
        view.sort_by_key(|(at, _)| *at);
        info.queue = view.into_iter().map(|(_, e)| e).collect();
    }

    /// The item the click's start plays: the one `play` or `go_next` queued, else the ready one (CORE-API 11,
    /// 2026-11-30 player phase 3).
    fn click_item(&self) -> Option<((usize, u32), &SetlistItem)> {
        let item = match self.launch {
            Some(l) => l.armed.1?,
            None => self.sel?,
        };
        self.row(item).map(|it| (item, it))
    }

    /// The block that plays and the arrangement position, when the item plays (or is ready to play) an arrangement
    /// (CORE-API 11, 2026-11-30 player phase 5).
    fn arr_view(&self, info: &mut TransportInfo, song: &CatalogSong, arr: Option<(usize, usize)>, pos: u64) {
        let Some((index, block)) = arr else { return };
        let Some(timeline) = song.arrangements.get(index) else { return };
        let Some(b) = timeline.blocks().get(block) else { return };
        let count = timeline.blocks().len() as u32;
        info.block = Some(BlockInfo { id: b.id.clone(), index: block as u32, count });
        info.arr_position = timeline.arr_position(block, pos);
        info.arr_length = Some(timeline.length());
    }

    fn locate(&self, info: &mut TransportInfo, tl: &Timeline, pos: u64) {
        info.position = pos;
        info.section_id = tl.section_at(pos).map(|i| tl.sections()[i].id.clone());
        let bb = tl.bar_beat(pos);
        info.bar = bb.bar;
        info.beat = bb.beat;
    }

    /// The transition that runs at engine time `t`: the old song, the kind and what is left of it (CORE-API 11,
    /// 2026-11-30).
    fn transition_view(&self, t: u64) -> Option<TransitionInfo> {
        let o = self.outgoing?;
        let song = self.song_in(o.song, o.retired)?;
        let ms_left = samples_to_ms(self.out_end(&o).saturating_sub(t));
        Some(TransitionInfo { kind: o.kind, from_song_id: song.song.id.clone(), ms_left })
    }

    fn pending_view(&self, m: &Main, tl: &Timeline, pos: u64) -> Option<Pending> {
        if let Some(f) = m.gains.fade {
            let ms_left = samples_to_ms(f.left(self.last_t));
            return Some(Pending::FadeOut { by: self.by.map(|b| b.to_string()), ms_left });
        }
        if let Some(act) = self.pending.filter(|a| !matches!(a.kind, ActKind::Seek { .. })) {
            let at_sample = self.act_sample(m, act.at, pos);
            return Some(match act.kind {
                ActKind::Jump { section, adopt, .. } => {
                    let section = self.jump_song(m, adopt)?.timeline.sections().get(section)?;
                    Pending::Jump { section_id: section.id.clone(), at_sample }
                }
                ActKind::Stop => Pending::Stop { at_sample },
                // A seek splices at once and a go_next is in the queue: `pending_view` shows neither.
                ActKind::Seek { .. } | ActKind::GoNext { .. } => return None,
            });
        }
        if let Some((r, end)) = self.repeat_end(m, pos) {
            let section_id = tl.sections()[r.section].id.clone();
            return Some(if r.exiting {
                Pending::VampExit { section_id, at_sample: end }
            } else {
                Pending::Loop { section_id, at_sample: end }
            });
        }
        let n = self.next?;
        let item = self.row(n.item)?;
        Some(Pending::NextItem { index: n.item.1, item_id: item.id.clone(), song_id: item.song_id.clone() })
    }

    /// The repeat that runs (CORE-API 11, 2026-11-30): a loop and a vamp show as `keep`, a vamp that is exiting is
    /// still shown until it ends.
    fn repeat_view(&self, tl: &Timeline) -> Option<RepeatInfo> {
        let r = self.repeat?;
        let section = tl.sections().get(r.section)?;
        let mode = if r.remaining.is_some() { RepeatMode::Once } else { RepeatMode::Keep };
        Some(RepeatInfo { section_id: section.id.clone(), mode, passes: r.passes })
    }

    /// The queue: every entry that will happen, in that order (CORE-API 11, 2026-11-30). Allocates: it builds the
    /// push, off the audio thread.
    fn queue_view(&self, m: &Main, song: &CatalogSong, pos: u64) -> Vec<QueueEntry> {
        let tl = &song.timeline;
        let by = |e: Entry| e.by.map(|b| b.to_string());
        let mut view: Vec<(u64, QueueEntry)> = Vec::new();
        if let Some(act) = self.pending.filter(|a| a.entry.id != 0 && !matches!(a.kind, ActKind::Seek { .. })) {
            let at = self.act_sample(m, act.at, pos);
            let bars_left = self.arr_bars_until(m, tl, pos, at).or_else(|| tl.bars_until(pos, at));
            let (id, who) = (act.entry.id, by(act.entry));
            match act.kind {
                ActKind::Jump { section: s, adopt, .. } => {
                    if let Some(section) = self.jump_song(m, adopt).and_then(|song| song.timeline.sections().get(s)) {
                        let section_id = section.id.clone();
                        let entry = QueueEntry::Jump { id, by: who, bars_left, section_id, at_sample: at };
                        view.push((m.time_of(at), entry));
                    }
                }
                ActKind::Stop => {
                    view.push((m.time_of(at), QueueEntry::Stop { id, by: who, bars_left, at_sample: at }));
                }
                ActKind::GoNext { .. } => {
                    if let Some(item) = self.next_item_after(*m).and_then(|i| self.row(i)) {
                        let entry = QueueEntry::GoNext {
                            id,
                            by: who,
                            bars_left,
                            item_id: item.id.clone(),
                            song_id: item.song_id.clone(),
                        };
                        view.push((m.time_of(at), entry));
                    }
                }
                // A seek splices at once: it is never in the queue.
                ActKind::Seek { .. } => {}
            }
        }
        if let Some(n) = self.next {
            if let Some(item) = self.row(n.item) {
                // An arrangement's item ends in arrangement time and counts its own blocks' bars (CORE-API 11,
                // 2026-11-30 player phase 5): its last block may end at a song position the playhead left long ago,
                // which would sort the entry into the past, before a stop or a jump it follows.
                let (at, bars_left) = match self.arr_of(m) {
                    Some(arr) => {
                        let cur = arr.arr_position(m.block(), pos).unwrap_or(0);
                        let at = self.last_t.saturating_add(arr.length().saturating_sub(cur));
                        (at, Some(self.arr_bars(tl, arr, cur, arr.length())))
                    }
                    None => {
                        let end = m.end();
                        (m.time_of(end), tl.bars_until(pos, end))
                    }
                };
                // Without sections there is no telling when the next item starts (CORE-API 11).
                let bars_left = bars_left.filter(|_| !tl.sections().is_empty());
                let entry = QueueEntry::NextItem {
                    id: n.entry.id,
                    by: by(n.entry),
                    bars_left,
                    index: n.item.1,
                    item_id: item.id.clone(),
                    song_id: item.song_id.clone(),
                };
                view.push((at, entry));
            }
        }
        if let Some(f) = m.gains.fade {
            // A fade out is a length in milliseconds, not a position in bars; its entry carries what is left of it.
            let ms_left = samples_to_ms(f.left(self.last_t));
            let entry = QueueEntry::FadeOut { id: f.entry.id, by: by(f.entry), bars_left: None, ms_left };
            view.push((f.t0 + f.len, entry));
        }
        view.sort_by_key(|(at, _)| *at);
        view.into_iter().map(|(_, entry)| entry).collect()
    }
}

/// The arrangement a jump works in, and whether it is the `current` catalog's: that one's arrangement of the same id as
/// the one that plays (`playing`'s, by `index`; a jump moves the play onto it), else the one that plays (CORE-API 11,
/// 2026-11-30 player phase 5). One that reaches past `song_end`, the song's end as it plays, is only for its next start.
fn jump_arr<'a>(
    current: Option<&'a CatalogSong>,
    playing: &'a CatalogSong,
    index: usize,
    song_end: u64,
) -> Option<(usize, &'a ArrTimeline, bool)> {
    let own = playing.arrangements.get(index)?;
    let fresh = current.filter(|song| song.song.id == playing.song.id).and_then(|song| {
        let i = song.arrangements.iter().position(|a| a.id() == own.id())?;
        Some((i, &song.arrangements[i], true))
    });
    Some(fresh.filter(|(_, a, _)| a.blocks().iter().all(|b| b.end <= song_end)).unwrap_or((index, own, false)))
}

/// The jump to `block` of the arrangement `jump_arr` named.
fn jump_to_block(index: usize, arr: &ArrTimeline, fresh: bool, block: usize) -> ActKind {
    let b = &arr.blocks()[block];
    ActKind::Jump { pos: Some(b.start), block: Some(block), section: b.section, adopt: fresh.then_some(index) }
}

/// True when `row` can start `song` from `section`: the arrangement it names is the song's, and one of its blocks plays
/// that section (a row that names none starts anywhere).
fn can_start(song: &CatalogSong, row: Option<&SetlistItem>, section: Option<usize>) -> bool {
    let Some(row) = row.filter(|row| row.arrangement_id.is_some()) else { return true };
    song.arrangement_of(row).is_some_and(|arr| section.is_none_or(|s| arr.block_of_section(s, 0).is_some()))
}

/// A start that has not begun, in a new catalog: its song, its row and its section found again by id. None when one of
/// them is gone, or the row has another song, or its arrangement no longer plays that section.
fn move_armed(old: &Catalog, new: &Catalog, (key, item, section, bars): Armed) -> Option<Armed> {
    let was = old.song(key)?;
    let key = new.song_key(&was.song.id)?;
    let song = new.song(key)?;
    let moved = match item {
        Some((s, i)) => Some(remap_item(old, new, s, i)?),
        None => None,
    };
    let from = match section {
        Some(s) => Some(song.timeline.section_index(&was.song.sections.get(s)?.id)?),
        None => None,
    };
    let (old_row, row) = (item.and_then(|i| old.row(i)), moved.and_then(|i| new.row(i)));
    let lost = can_start(was, old_row, section) && !can_start(song, row, from);
    if lost || row.is_some_and(|row| row.song_id != was.song.id) {
        return None;
    }
    Some((key, moved, from, row.map_or(bars, |row| row.count_in_bars)))
}

/// The section a command or a row names, if it names one; `not_found` for one the song does not have.
fn named_section(song: &CatalogSong, id: Option<&str>) -> Result<Option<usize>, ErrorCode> {
    id.map(|id| song.timeline.section_index(id).ok_or(ErrorCode::NotFound)).transpose()
}

/// `by` kept to `BY_CAPACITY` bytes, cut at a character boundary.
fn trimmed(by: &str) -> Option<ArrayString<BY_CAPACITY>> {
    let mut cut = by.len().min(BY_CAPACITY);
    while !by.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut name = ArrayString::new();
    name.push_str(&by[..cut]);
    Some(name)
}

/// A setlist item found again in a new catalog by setlist id and item id (SONG-PACKAGE 5): rows may move, be added
/// or be deleted while a song plays.
fn remap_item(old: &Catalog, new: &Catalog, list: usize, index: u32) -> Option<(usize, u32)> {
    let item = old.setlists.get(list)?.items.get(index as usize)?;
    find_item(new, &old.setlists[list].id, &item.id)
}

/// The row of that setlist id that has this item id.
fn find_item(new: &Catalog, setlist_id: &str, item_id: &str) -> Option<(usize, u32)> {
    let list = new.setlist_index(setlist_id)?;
    let index = new.setlists[list].items.iter().position(|item| item.id == item_id)?;
    Some((list, index as u32))
}

/// The deleted item's replacement: the first LATER row of the old list that still exists in the new one.
fn later_survivor(old: &Catalog, new: &Catalog, list: usize, index: u32) -> Option<(usize, u32)> {
    let old_list = old.setlists.get(list)?;
    old_list.items.iter().skip(index as usize + 1).find_map(|i| find_item(new, &old_list.id, &i.id))
}

/// A current item deleted while stopped: the first later surviving row, else the nearest earlier one.
fn deleted_survivor(old: &Catalog, new: &Catalog, list: usize, index: u32) -> Option<(usize, u32)> {
    let old_list = old.setlists.get(list)?;
    later_survivor(old, new, list, index)
        .or_else(|| old_list.items.iter().take(index as usize).rev().find_map(|i| find_item(new, &old_list.id, &i.id)))
}
