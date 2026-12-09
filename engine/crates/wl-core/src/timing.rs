//! A song's bar/beat grid, sample-exact, the count-in plan (SONG-PACKAGE section 4) and an arrangement laid out on it
//! (CORE-API 11, 2026-11-30 player phase 5). Built once per song off the audio thread; every query is allocation-free
//! so the transport can call it per block.

use crate::types::limits::{BPM, TS_DENOMINATORS};
use crate::types::{Arrangement, ErrorCode, Section, SectionKind, Song, TempoEntry, SAMPLE_RATE};

/// Milliseconds to samples at 48 kHz, rounded to the nearest sample.
pub fn ms_to_samples(ms: f64) -> u64 {
    (ms * SAMPLE_RATE as f64 / 1000.0).round().max(0.0) as u64
}

/// Bar lines or beat lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Grid {
    Bar,
    Beat,
}

/// A position as the `transport` push shows it: bar 1 beat 1 is `first_downbeat_sample`, beats are 1-based inside
/// the bar, and positions before the first downbeat (a pickup) have bar <= 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarBeat {
    pub bar: i32,
    pub beat: u32,
}

/// One tempo segment: it starts at `start` (a bar line) and runs to the next segment's start.
#[derive(Clone, Debug)]
struct Segment {
    entry: TempoEntry,
    start: u64,
    /// Beat length B = 48000 * 60 / bpm (a float).
    beat: f64,
    /// Bar length L = num * B.
    bar: f64,
    num: u32,
    /// The bar number of the segment's first bar line (bar 1 is the first downbeat).
    first_bar: i64,
    /// Where the next segment starts.
    end: Option<u64>,
}

impl Segment {
    fn step(&self, grid: Grid) -> f64 {
        match grid {
            Grid::Bar => self.bar,
            Grid::Beat => self.beat,
        }
    }

    /// Line n of this segment: round(a + n * step), always from a (n may be negative before the first downbeat).
    fn line(&self, n: i64, grid: Grid) -> i64 {
        (self.start as f64 + n as f64 * self.step(grid)).round() as i64
    }

    /// The index of the first line at or after `pos`.
    fn first_at_or_after(&self, pos: i64, grid: Grid) -> i64 {
        let mut n = ((pos - self.start as i64) as f64 / self.step(grid)).floor() as i64;
        while self.line(n, grid) < pos {
            n += 1;
        }
        while self.line(n - 1, grid) >= pos {
            n -= 1;
        }
        n
    }

    /// The index of the last line at or before `pos`.
    fn last_at_or_before(&self, pos: i64, grid: Grid) -> i64 {
        let mut n = ((pos - self.start as i64) as f64 / self.step(grid)).floor() as i64;
        while self.line(n + 1, grid) <= pos {
            n += 1;
        }
        while self.line(n, grid) > pos {
            n -= 1;
        }
        n
    }
}

/// One song's grid and sections.
#[derive(Clone, Debug)]
pub struct Timeline {
    segments: Vec<Segment>,
    sections: Vec<Section>,
    length: u64,
    first_downbeat: u64,
}

/// One block of an arrangement, laid out in song time (CORE-API 11, 2026-11-30 player phase 5): the span it plays
/// (its trim and its early offset applied), where it starts in arrangement time, and the section it plays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArrBlock {
    pub id: String,
    /// Index into the song's sections.
    pub section: usize,
    pub start: u64,
    pub end: u64,
    /// Where the block starts in arrangement time (the blocks before it, as they play).
    pub arr_start: u64,
}

/// An arrangement laid out (CORE-API 11, 2026-11-30 player phase 5). Built once per song and arrangement off the audio
/// thread; every query is allocation-free.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArrTimeline {
    id: String,
    blocks: Vec<ArrBlock>,
    length: u64,
}

impl ArrTimeline {
    /// Lays out `arrangement` on `song`'s grid. A block whose section the song does not have, or whose bars leave
    /// nothing to play, is left out (`song.save` refuses both, so only a hand-edited file reaches here).
    ///
    /// A block's span is its section cut on bar lines: `from_bar` and `to_bar` are 1-based, inclusive and inside the
    /// section, so bar 1 starts there (`from_bar` 1 keeps a pickup before the first bar line) and `to_bar` ends where
    /// the bar after it starts. `early_beats` moves the splice into the block that many beats early on both sides:
    /// the block starts there and the block before it ends there (CORE-API 11, 2026-11-30 player phase 5). It counts
    /// as 0 on the first block, and when the song before that point or the block before is shorter than it.
    pub fn new(song: &Song, timeline: &Timeline, arrangement: &Arrangement) -> Self {
        let mut blocks: Vec<ArrBlock> = Vec::with_capacity(arrangement.blocks.len());
        for block in &arrangement.blocks {
            let Some(section) = timeline.section_index(&block.section_id) else { continue };
            let (from, to) = trimmed_span(timeline, &song.sections[section], block.from_bar, block.to_bar);
            if to <= from {
                continue;
            }
            let mut start = from;
            if let Some(prev) = blocks.last_mut() {
                let early = early_samples(timeline, from, block.early_beats);
                if early > 0 && from >= early && prev.end.saturating_sub(prev.start) > early {
                    start -= early;
                    prev.end -= early;
                }
            }
            let arr_start = blocks.last().map_or(0, |p| p.arr_start + (p.end - p.start));
            blocks.push(ArrBlock { id: block.id.clone(), section, start, end: to, arr_start });
        }
        let length = blocks.last().map_or(0, |b| b.arr_start + (b.end - b.start));
        ArrTimeline { id: arrangement.id.clone(), blocks, length }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn blocks(&self) -> &[ArrBlock] {
        &self.blocks
    }

    /// The arrangement's length in samples: the blocks as they play, one after the other.
    pub fn length(&self) -> u64 {
        self.length
    }

    /// The song position the arrangement's audio ends at.
    pub fn end(&self) -> u64 {
        self.blocks.last().map_or(0, |b| b.end)
    }

    /// The index of the block with this id.
    pub fn block_index(&self, block_id: &str) -> Option<usize> {
        self.blocks.iter().position(|b| b.id == block_id)
    }

    /// The block that plays at song position `pos`: one that begins exactly there (a jump, a seek and a start land
    /// on a block's first sample), else the first one that holds it, else the last one that started (a gap between
    /// blocks plays the block before it). Before the first block that is the first one.
    pub fn block_at(&self, pos: u64) -> Option<usize> {
        if self.blocks.is_empty() {
            return None;
        }
        if let Some(i) = self.blocks.iter().position(|b| b.start == pos) {
            return Some(i);
        }
        if let Some(i) = self.blocks.iter().position(|b| b.start < pos && pos < b.end) {
            return Some(i);
        }
        Some(self.blocks.iter().rposition(|b| pos >= b.start).unwrap_or(0))
    }

    /// `arr_position(pos, block)`: where a song position in `block` is in arrangement time.
    pub fn arr_position(&self, block: usize, pos: u64) -> Option<u64> {
        let b = self.blocks.get(block)?;
        Some(b.arr_start + pos.clamp(b.start, b.end) - b.start)
    }

    /// `from_arr(arr_pos)`: the block an arrangement position plays, and the song position in it (clamped to the
    /// block and to the arrangement).
    pub fn from_arr(&self, arr_pos: u64) -> Option<(usize, u64)> {
        if self.blocks.is_empty() {
            return None;
        }
        let block = self.blocks.iter().rposition(|b| arr_pos >= b.arr_start).unwrap_or(0);
        let b = &self.blocks[block];
        Some((block, b.start + (arr_pos.saturating_sub(b.arr_start)).min(b.end - b.start)))
    }

    /// The block a jump to `section` plays: the first one from block `from` on, else the nearest earlier one.
    pub fn block_of_section(&self, section: usize, from: usize) -> Option<usize> {
        let forward = (from.min(self.blocks.len())..self.blocks.len()).find(|&i| self.blocks[i].section == section);
        forward.or_else(|| {
            (0..from.min(self.blocks.len())).rev().find(|&i| self.blocks[i].section == section)
        })
    }
}

/// The span of `section` a block plays: `from_bar` and `to_bar` are 1-based, inclusive and inside the section, and
/// the trim lands on bar lines (SONG-PACKAGE 4). Bar 1 starts at the section's start (a pickup before its first bar
/// line is part of it) and the bar grid is the one in force there.
fn trimmed_span(timeline: &Timeline, section: &Section, from_bar: Option<u32>, to_bar: Option<u32>) -> (u64, u64) {
    let base = timeline.line_at_or_before(section.start_sample, Grid::Bar).unwrap_or(section.start_sample);
    let bars_after = |count: u64| {
        let mut line = base;
        for _ in 0..count {
            match timeline.line_at_or_after(line + 1, Grid::Bar) {
                Some(next) => line = next,
                None => break,
            }
        }
        line
    };
    let start = match from_bar.unwrap_or(1).max(1) {
        1 => section.start_sample,
        bar => bars_after(bar as u64 - 1).max(section.start_sample),
    };
    let end = match to_bar {
        Some(bar) => bars_after(bar.max(1) as u64).min(section.end_sample),
        None => section.end_sample,
    };
    (start.min(section.end_sample), end.max(start.min(section.end_sample)))
}

/// How many samples `early_beats` is at the tempo in force at `pos`; 0 for none.
fn early_samples(timeline: &Timeline, pos: u64, early_beats: u8) -> u64 {
    if early_beats == 0 {
        return 0;
    }
    let beat = SAMPLE_RATE as f64 * 60.0 / timeline.tempo_at(pos).bpm;
    (early_beats as f64 * beat).round() as u64
}

/// The count-in numbers, without the click list (the transport computes clicks from these per block).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CountInParts {
    pub downbeat: u64,
    pub lead_in: u64,
    pub stems_at: u64,
    /// Clicks in the count-in: bars * num.
    pub clicks: u32,
    pub num: u32,
    pub beat: f64,
}

impl CountInParts {
    /// Offset of click `i` (0-based): the last click is one beat before `lead_in`.
    pub fn click_at(&self, i: u32) -> u64 {
        let beats_before = self.clicks.saturating_sub(i) as f64;
        self.lead_in.saturating_sub((beats_before * self.beat).round() as u64)
    }

    pub fn accent(&self, i: u32) -> bool {
        self.num == 0 || i % self.num == 0
    }
}

impl Timeline {
    /// Builds the grid from `song.tempo_map`. `bad_message` when the map breaks SONG-PACKAGE 3: first entry at
    /// `first_downbeat_sample`, every later entry ON a bar line of the segment before it, sorted, bpm 20..300,
    /// den 2, 4, 8 or 16.
    pub fn new(song: &Song) -> Result<Self, ErrorCode> {
        Self::build(song).map_err(|_| ErrorCode::BadMessage)
    }

    /// `new` with the reason a tempo map is refused (for `library::check_song`).
    pub(crate) fn build(song: &Song) -> Result<Self, String> {
        let map = &song.tempo_map;
        let first = map.first().ok_or_else(|| "the tempo map is empty".to_string())?;
        if first.at_sample != song.first_downbeat_sample {
            return Err(format!(
                "the first entry is at sample {} but first_downbeat_sample is {}",
                first.at_sample, song.first_downbeat_sample
            ));
        }
        let mut segments: Vec<Segment> = Vec::with_capacity(map.len());
        for (i, e) in map.iter().enumerate() {
            if !(e.bpm.is_finite() && BPM.contains(&e.bpm)) {
                return Err(format!("entry {i}: bpm {} is outside 20..300", e.bpm));
            }
            if !TS_DENOMINATORS.contains(&e.ts.den()) {
                return Err(format!("entry {i}: time signature denominator {} is not 2, 4, 8 or 16", e.ts.den()));
            }
            if e.ts.num() == 0 {
                return Err(format!("entry {i}: time signature numerator must be at least 1"));
            }
            let beat = SAMPLE_RATE as f64 * 60.0 / e.bpm;
            let bar = beat * e.ts.num() as f64;
            let first_bar = match segments.last_mut() {
                None => 1,
                Some(prev) => {
                    if e.at_sample <= prev.start {
                        return Err(format!("entry {i}: at_sample {} is not after the entry before it", e.at_sample));
                    }
                    let n = prev.first_at_or_after(e.at_sample as i64, Grid::Bar);
                    if prev.line(n, Grid::Bar) != e.at_sample as i64 {
                        return Err(format!(
                            "entry {i}: at_sample {} is not on a bar line of the segment before it",
                            e.at_sample
                        ));
                    }
                    prev.end = Some(e.at_sample);
                    prev.first_bar + n
                }
            };
            segments.push(Segment {
                entry: e.clone(),
                start: e.at_sample,
                beat,
                bar,
                num: e.ts.num(),
                first_bar,
                end: None,
            });
        }
        Ok(Timeline {
            segments,
            sections: song.sections.clone(),
            length: song.length_samples,
            first_downbeat: song.first_downbeat_sample,
        })
    }

    /// The song length in samples.
    pub fn length(&self) -> u64 {
        self.length
    }

    /// The song's sections, as in song.json.
    pub fn sections(&self) -> &[Section] {
        &self.sections
    }

    /// The segment in force at `pos` (the first one before the first downbeat).
    fn segment(&self, pos: u64) -> &Segment {
        let i = self.segments.partition_point(|s| s.start <= pos);
        &self.segments[i.saturating_sub(1)]
    }

    /// The first grid line at or after `pos`, with no song-end limit.
    fn grid_line(&self, pos: u64, grid: Grid) -> u64 {
        if pos <= self.first_downbeat {
            return self.first_downbeat;
        }
        let seg = self.segment(pos);
        let n = seg.first_at_or_after(pos as i64, grid);
        let line = seg.line(n, grid).max(0) as u64;
        match seg.end {
            Some(end) if line > end => end,
            _ => line,
        }
    }

    /// The first bar (or beat) line at or after `pos`, None past the song's end. In a segment that starts at sample
    /// a, with beat B = 48000 * 60 / bpm (a float) and bar L = num * B, bar line n is round(a + n * L) and beat line
    /// m is round(a + m * B), always from a, never accumulated. Before `first_downbeat_sample` there are no lines
    /// (our reading), so any earlier position gives `first_downbeat_sample`. A line exactly at the song's end is
    /// still a line (our reading).
    pub fn line_at_or_after(&self, pos: u64, grid: Grid) -> Option<u64> {
        let line = self.grid_line(pos, grid);
        (line <= self.length).then_some(line)
    }

    /// That same line with no song-end limit: where the click goes on from the grid a song left (CORE-API 11,
    /// 2026-11-30 player phase 3).
    pub fn line_past_end(&self, pos: u64, grid: Grid) -> u64 {
        self.grid_line(pos, grid)
    }

    /// How many bars `start .. end` holds: the bar `start` falls in, plus every bar line inside it (the check
    /// `song.save` makes on an arrangement block's `from_bar` and `to_bar`, CORE-API 11, 2026-11-30 phase 5).
    pub fn bars_in(&self, start: u64, end: u64) -> u32 {
        let mut bars = 1;
        let mut line = self.grid_line(start.saturating_add(1), Grid::Bar);
        while line < end {
            bars += 1;
            match self.line_at_or_after(line + 1, Grid::Bar) {
                Some(next) if next > line => line = next,
                _ => break,
            }
        }
        bars
    }

    /// True when `pos` is exactly a bar line (the editor warns about a section start that is not).
    pub fn is_bar_line(&self, pos: u64) -> bool {
        pos >= self.first_downbeat && self.grid_line(pos, Grid::Bar) == pos
    }

    /// The last bar (or beat) line at or before `pos`: where a transition starts when its length ends off the grid
    /// (CORE-API 11, 2026-11-30). None before the first downbeat, where there are no lines.
    pub fn line_at_or_before(&self, pos: u64, grid: Grid) -> Option<u64> {
        if pos < self.first_downbeat {
            return None;
        }
        let seg = self.segment(pos);
        let n = seg.last_at_or_before(pos as i64, grid);
        let line = (seg.line(n, grid).max(0) as u64).min(pos);
        Some(line.max(self.first_downbeat).min(pos))
    }

    /// The whole bars from `from` until `to`: 0 in the last bar, 0 when `to` is behind. None before the first
    /// downbeat, where there are no bar lines (our reading): the queue's `bars_left` (CORE-API 11, 2026-11-30).
    pub fn bars_until(&self, from: u64, to: u64) -> Option<i32> {
        if from < self.first_downbeat {
            return None;
        }
        let to = to.max(from);
        Some((self.bar_beat(to).bar - self.bar_beat(from).bar).max(0))
    }

    /// Bar and beat of `pos` (for the `transport` push).
    pub fn bar_beat(&self, pos: u64) -> BarBeat {
        let seg = self.segment(pos);
        let p = pos as i64;
        let k = seg.last_at_or_before(p, Grid::Bar);
        let m = seg.last_at_or_before(p, Grid::Beat);
        let num = seg.num.max(1) as i64;
        let beat = (m - k * num + 1).clamp(1, num) as u32;
        let bar = (seg.first_bar + k).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        BarBeat { bar, beat }
    }

    /// The tempo entry in force at `pos` (the first one before the first downbeat).
    pub fn tempo_at(&self, pos: u64) -> &TempoEntry {
        &self.segment(pos).entry
    }

    /// Index of the section that contains `pos` (start <= pos < end), if any.
    pub fn section_at(&self, pos: u64) -> Option<usize> {
        self.sections.iter().position(|s| s.start_sample <= pos && pos < s.end_sample)
    }

    /// Index of a section by id.
    pub fn section_index(&self, section_id: &str) -> Option<usize> {
        self.sections.iter().position(|s| s.id == section_id)
    }

    /// The first section of `kind` that starts after `pos` (MIDI `transport.jump_next_kind`).
    pub fn next_section_of_kind(&self, pos: u64, kind: SectionKind) -> Option<usize> {
        self.sections.iter().position(|s| s.kind == kind && s.start_sample > pos)
    }

    /// The count-in numbers for playing from `start` with `bars` count-in bars (no allocation).
    pub(crate) fn count_in_parts(&self, start: u64, bars: u8) -> CountInParts {
        let downbeat = self.grid_line(start, Grid::Bar);
        let seg = self.segment(start);
        let clicks = bars as u32 * seg.num;
        let count_len = (clicks as f64 * seg.beat).round() as u64;
        let pickup = downbeat.saturating_sub(start);
        let lead_in = pickup.max(count_len);
        CountInParts { downbeat, lead_in, stems_at: lead_in - pickup, clicks, num: seg.num, beat: seg.beat }
    }

    /// The count-in before playing from song position `start` with `bars` count-in bars (0, 1 or 2).
    pub fn count_in(&self, start: u64, bars: u8) -> CountInPlan {
        let p = self.count_in_parts(start, bars);
        CountInPlan {
            downbeat: p.downbeat,
            lead_in: p.lead_in,
            stems_at: p.stems_at,
            clicks: (0..p.clicks).map(|i| CountInClick { at: p.click_at(i), accent: p.accent(i) }).collect(),
        }
    }
}

/// What play does up to the first bar line (SONG-PACKAGE 4, count-in). Offsets are samples from the moment play
/// takes effect. The count-in is a click synthesised by the engine (not the click stem), `bars` bars at the tempo in
/// force at the start position, routed like `click` (ears only), ending exactly on the start position's bar line.
/// Stem audio before that line (a pickup) plays under the count-in; a pickup longer than the count-in delays the
/// count-in, so the pickup is never cut.
#[derive(Clone, Debug, PartialEq)]
pub struct CountInPlan {
    /// The bar line the count-in ends on: the first bar line at or after the start position.
    pub downbeat: u64,
    /// Offset of that bar line: max(pickup, count-in length), pickup = downbeat - start.
    pub lead_in: u64,
    /// Offset at which stem audio starts (at song position `start`): lead_in - pickup.
    pub stems_at: u64,
    /// One click per beat of the count-in, the last one a beat before `lead_in`; accent on each bar's first beat.
    /// Empty when bars = 0.
    pub clicks: Vec<CountInClick>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CountInClick {
    /// Offset from the moment play takes effect.
    pub at: u64,
    pub accent: bool,
}
