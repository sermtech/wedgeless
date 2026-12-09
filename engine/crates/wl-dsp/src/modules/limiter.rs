//! limiter module (dsp/CONTRACT.md, Phase 2 modules): the main-bus true-peak safety limiter.
//!
//! Path: a polyphase detector finds the linked peak, the needed gain is held over the look-ahead, released in one pole
//! (or by DualRelease), smoothed by three box filters whose support fits inside the hold, applied to the delayed
//! audio, and a final sample guard clamps the output to the delayed ceiling.
use crate::delay::DelayLine;
use crate::error::DspError;
use crate::fastmath::gain_to_db;
use crate::gain_reduction::{DualRelease, coefficient};
use crate::model::ParamMap;
use crate::module::{BlockIo, Curve, Module, ModuleMeter, ParamInfo, ParamMeta, ProcessConfig, Scale, Unit, nearest_step, parse_state};
use std::collections::BTreeMap;
use crate::settle;
use crate::smooth::{Segments, SmoothKind, Smoother, db_to_gain};
use std::f64::consts::PI;
use crate::window::SlidingMin;

const NAME: &str = "limiter";
const CEILING_MIN: f32 = -12.0;
const CEILING_MAX: f32 = 0.0;
const CEILING_DEFAULT: f32 = -1.0;
const RELEASE_MIN: f32 = 10.0;
const RELEASE_MAX: f32 = 1000.0;
const RELEASE_DEFAULT: f32 = 100.0;
/// release_mode: 0 single (the f64 one-pole), 1 dual (DualRelease).
const RELEASE_MODE_STEPS: [f32; 2] = [0.0, 1.0];
const RELEASE_MODE_LABELS: [(f32, &str); 2] = [(0.0, "Single"), (1.0, "Dual")];
const PARAMS: [ParamInfo; 3] = [
    ParamInfo { name: "ceiling_db", min: CEILING_MIN, max: CEILING_MAX, default: CEILING_DEFAULT },
    ParamInfo { name: "release_ms", min: RELEASE_MIN, max: RELEASE_MAX, default: RELEASE_DEFAULT },
    ParamInfo { name: "release_mode", min: 0.0, max: 1.0, default: 0.0 },
];
const CEILING_RAMP_MS: f32 = 20.0;

const OVERSAMPLE: usize = 4;
/// At 4x, 3-point parabolic interpolation on the |y| stream reads between the 4x points (dsp/CONTRACT.md, limiter).
const PARABOLIC: bool = OVERSAMPLE == 4;
/// Signalsmith's depth-3 box ratios: three boxes of these shares of (support - 1) give -50 dB side lobes.
const BOX_RATIOS: [f64; 2] = [0.404_078_6, 0.334_851_5];
/// The detector's FIR delay in samples. Each phase has 2 * this + 1 taps of plain sinc: the reconstruction itself,
/// cut off at fs/2 with no window. A window or a higher cutoff measurably under-read full-scale patterns near Nyquist.
const FIR_DELAY: usize = 32;
const FIR_TAPS: usize = 2 * FIR_DELAY + 1;
/// Worst under-read between 8x points at Nyquist is 0.167 dB, plus the FIR's ripple. Sized on a settled Nyquist phase
/// flip, whose peak the FIR reads 0.50 dB low at 44.1 kHz, to keep 0.02 dB under the contract's +0.05 dB at 44.1 and 48 kHz.
const DETECTOR_MARGIN_DB: f32 = 0.47;
/// Samples on each side of a detected peak that also get its full reduction, for the reconstruction filter's main lobe.
const MAX_GUARD: usize = 8;
/// Hold after a peak (dsp/CONTRACT.md): the gain stays at or below a peak's required gain for at least
/// round(HOLD_MS * fs) output samples after that peak leaves, longer than the 12.5 ms between the peaks of a 40 Hz
/// tone, so the release cannot follow a bass cycle (2 ms measured 5.6% THD on 40 Hz at release 10 ms). No added latency.
const HOLD_MS: f64 = 13.0;
/// Input is limited to +60 dBFS, which keeps every gain above MIN_GAIN and the box sums exact in f64.
const MAX_INPUT: f32 = 1024.0;
const MIN_GAIN: f32 = 1.0 / (1u32 << 20) as f32;
/// A release this close to its target lands on it, so the gain returns to exactly 1.0.
const RELEASE_SNAP: f64 = 1e-6;

/// One row of FIR_TAPS per phase, oldest sample first. Phase p reads the input at n - FIR_DELAY + p / OVERSAMPLE.
fn design_detector() -> Vec<f32> {
    let mut table = Vec::with_capacity(OVERSAMPLE * FIR_TAPS);
    for phase in 0..OVERSAMPLE {
        let mut row = [0.0f64; FIR_TAPS];
        for (tap, value) in row.iter_mut().enumerate() {
            let u = FIR_DELAY as f64 + phase as f64 / OVERSAMPLE as f64 - tap as f64;
            *value = if u == 0.0 { 1.0 } else { (PI * u).sin() / (PI * u) };
        }
        let dc: f64 = row.iter().sum();
        table.extend(row.iter().map(|value| (value / dc) as f32));
    }
    table
}

/// The linear limit for a ceiling in dB: less the detector's margin.
fn limit_of(ceiling_db: f32) -> f32 {
    db_to_gain(ceiling_db - DETECTOR_MARGIN_DB)
}

fn clean(sample: f32) -> f32 {
    if sample.is_finite() { sample.clamp(-MAX_INPUT, MAX_INPUT) } else { 0.0 }
}

/// A moving average with an exact running sum: every input is an f32 in MIN_GAIN..=1.0, so the f64 sum never rounds.
struct BoxFilter {
    values: Vec<f32>,
    position: usize,
    sum: f64,
}

impl BoxFilter {
    fn new(length: usize) -> Self {
        Self { values: vec![1.0; length], position: 0, sum: length as f64 }
    }

    fn next(&mut self, value: f32) -> f32 {
        self.sum += value as f64 - self.values[self.position] as f64;
        self.values[self.position] = value;
        self.position += 1;
        if self.position == self.values.len() {
            self.position = 0;
        }
        (self.sum / self.values.len() as f64) as f32
    }

    fn reset(&mut self) {
        self.values.fill(1.0);
        self.position = 0;
        self.sum = self.values.len() as f64;
    }

    /// Audio-safe. The values, position and exact sum of a filter of the same length (adopt_state checks it).
    fn copy_from(&mut self, from: &BoxFilter) {
        self.values.copy_from_slice(&from.values);
        self.position = from.position;
        self.sum = from.sum;
    }
}

/// Audio-safe. The 4x |y| values of this sample run through the parabola, with the two previous values in 'carry'.
/// For a local maximum b of (a, b, c), with d1 = b - a and d2 = b - c, the vertex is b + (d1 - d2)^2 / (8 (d1 + d2)),
/// the contract's b + (a - c)^2 / (8 (2b - a - c)) written so it stays within b + (d1 + d2) / 8 in f32.
fn parabolic_peak(values: &[f32; OVERSAMPLE], carry: &mut [f32; 2], peak: f32) -> f32 {
    let mut peak = peak;
    let [mut a, mut b] = *carry;
    for &c in values {
        peak = peak.max(c);
        let (d1, d2) = (b - a, b - c);
        if d1 >= 0.0 && d2 >= 0.0 && d1 + d2 > 0.0 {
            peak = peak.max(b + (d1 - d2) * (d1 - d2) / (8.0 * (d1 + d2)));
        }
        a = b;
        b = c;
    }
    *carry = [a, b];
    peak
}

/// The FIR history of one channel, written twice so the newest FIR_TAPS are always one contiguous slice.
struct History {
    samples: Vec<f32>,
    position: usize,
}

impl History {
    fn new() -> Self {
        Self { samples: vec![0.0; 2 * FIR_TAPS], position: 0 }
    }

    fn push(&mut self, sample: f32) -> &[f32] {
        let at = self.position;
        self.samples[at] = sample;
        self.samples[at + FIR_TAPS] = sample;
        self.position = (at + 1) % FIR_TAPS;
        &self.samples[at + 1..=at + FIR_TAPS]
    }

    fn reset(&mut self) {
        self.samples.fill(0.0);
        self.position = 0;
    }

    /// Audio-safe. Both histories hold 2 * FIR_TAPS samples.
    fn copy_from(&mut self, from: &History) {
        self.samples.copy_from_slice(&from.samples);
        self.position = from.position;
    }
}

/// Everything sized by prepare.
struct Prepared {
    table: Vec<f32>,
    history: [History; 2],
    /// The two previous 4x |y| values of each channel, for the parabola.
    carry: [[f32; 2]; 2],
    delay: [DelayLine; 2],
    hold: SlidingMin,
    smooth: [BoxFilter; 3],
    gains: Vec<f32>,
    /// The guard's limit C per sample, delayed by the latency like the audio.
    guard: Vec<f32>,
    guard_delay: DelayLine,
    /// The limits of the last FIR_DELAY samples, a ring: the slot at 'limit_at' holds limit(n - FIR_DELAY), the limit
    /// of the sample the detector is centred on, which that sample's guard uses.
    limits: [f32; FIR_DELAY],
    limit_at: usize,
    /// db_to_gain(DETECTOR_MARGIN_DB): the limit times this is the ceiling.
    margin: f32,
    latency: u32,
    sample_rate: u32,
}

impl Prepared {
    /// True when every buffer of from has the size of self's, so adopt_state copies all or nothing.
    fn same_sizes(&self, from: &Prepared) -> bool {
        let line = |a: &DelayLine, b: &DelayLine| a.max_delay() == b.max_delay() && a.delay() == b.delay();
        self.sample_rate == from.sample_rate
            && self.latency == from.latency
            && self.gains.len() == from.gains.len()
            && self.guard.len() == from.guard.len()
            && self.hold.capacity() == from.hold.capacity()
            && self.delay.iter().zip(&from.delay).all(|(a, b)| line(a, b))
            && line(&self.guard_delay, &from.guard_delay)
            && self.smooth.iter().zip(&from.smooth).all(|(a, b)| a.values.len() == b.values.len())
    }

    /// Audio-safe. Every audio state of from, whose sizes same_sizes has checked.
    fn copy_from(&mut self, from: &Prepared) {
        for (history, source) in self.history.iter_mut().zip(&from.history) {
            history.copy_from(source);
        }
        self.carry = from.carry;
        for (line, source) in self.delay.iter_mut().zip(&from.delay) {
            line.copy_from(source);
        }
        self.guard_delay.copy_from(&from.guard_delay);
        self.limits = from.limits;
        self.limit_at = from.limit_at;
        self.hold.copy_from(&from.hold);
        for (filter, source) in self.smooth.iter_mut().zip(&from.smooth) {
            filter.copy_from(source);
        }
    }
}

pub struct Limiter {
    prepared: Option<Prepared>,
    ceiling_db: Smoother,
    release_ms: f32,
    release_coeff: f64,
    /// In f64 so a long release cannot stall short of its target on f32 rounding.
    envelope: f64,
    /// The linear limit of the last sample (ceiling less the detector margin).
    limit: Segments,
    /// 0 single, 1 dual.
    release_mode: f32,
    dual: DualRelease,
    /// The released gain of the last sample, where a release mode switch starts the new path.
    released: f32,
    /// Meter: a sample processed since prepare, the gain of the last output sample, and over the span since the last
    /// meter call the lowest applied gain, the largest detector peak and the guard's clamps.
    processed: bool,
    last_gain: f32,
    lowest_gain: f32,
    level: f32,
    events: u32,
}

impl Limiter {
    pub fn new() -> Self {
        Self {
            prepared: None,
            ceiling_db: Smoother::new(SmoothKind::Linear, CEILING_DEFAULT),
            release_ms: RELEASE_DEFAULT,
            release_coeff: 1.0,
            envelope: 1.0,
            limit: Segments::new(CEILING_DEFAULT, limit_of),
            release_mode: 0.0,
            dual: DualRelease::new(),
            released: 1.0,
            processed: false,
            last_gain: 1.0,
            lowest_gain: 1.0,
            level: 0.0,
            events: 0,
        }
    }

    fn update_release(&mut self) {
        if let Some(prepared) = &self.prepared {
            self.release_coeff = coefficient(prepared.sample_rate, self.release_ms);
        }
        self.dual.set_times(0.0, self.release_ms);
    }

    /// The new path starts from the current reduction, so a switch never steps.
    fn set_release_mode(&mut self, value: f32) {
        let mode = nearest_step(&RELEASE_MODE_STEPS, value);
        if mode == self.release_mode {
            return;
        }
        self.release_mode = mode;
        self.start_release_path();
    }

    /// The path of release_mode starts from the released gain of the last sample.
    fn start_release_path(&mut self) {
        if self.release_mode == 1.0 {
            self.dual.reset_to(0.0 - gain_to_db(self.released));
        } else {
            self.envelope = f64::from(self.released);
        }
    }

    /// After a snap: drop any running segment and sit exactly at the smoother's level.
    fn restart_at_current(&mut self) {
        self.limit.snap(&self.ceiling_db, limit_of);
    }

    /// A lower ceiling reaches detection at once; the look-ahead shapes the gain. A higher one ramps from the limit in use.
    fn move_ceiling(&mut self, db: f32) {
        if db == self.ceiling_db.target() {
            return;
        }
        let now_db = 20.0 * self.limit.gain().log10() + DETECTOR_MARGIN_DB;
        self.ceiling_db.snap(db.min(now_db));
        self.restart_at_current();
        self.ceiling_db.set_target(db);
    }

    fn release_toward(&mut self, held: f32) -> f32 {
        if self.release_mode == 1.0 {
            // Attack 0, so the dual gain is never above the held one by more than fastmath's error; min makes it never.
            // MIN_GAIN keeps the box sums exact; held is never below it.
            self.released = self.dual.next(0.0 - gain_to_db(held), false).min(held).max(MIN_GAIN);
            return self.released;
        }
        let target = held as f64;
        if target <= self.envelope {
            self.envelope = target;
        } else {
            self.envelope += self.release_coeff * (target - self.envelope);
            if target - self.envelope < RELEASE_SNAP {
                self.envelope = target;
            }
        }
        self.released = (self.envelope as f32).min(held);
        self.released
    }
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new()
    }
}

/// Audio-safe. Phase 0 is the centre sample itself; the other rows interpolate between it and the next one.
fn phase_peak(table: &[f32], window: &[f32], carry: &mut [f32; 2], peak: f32) -> f32 {
    let mut values = [0.0f32; OVERSAMPLE];
    values[0] = window[FIR_DELAY].abs();
    for (value, row) in values.iter_mut().zip(table.chunks_exact(FIR_TAPS)).skip(1) {
        let mut sum = 0.0f32;
        for (coefficient, sample) in row.iter().zip(window) {
            sum += coefficient * sample;
        }
        *value = sum.abs();
    }
    if PARABOLIC {
        return parabolic_peak(&values, carry, peak);
    }
    values.iter().fold(peak, |peak, value| peak.max(*value))
}

/// Audio-safe. The gain, then the final sample guard: y within -C..=C. Returns how many samples it clamped.
fn apply(audio: &mut [f32], gains: &[f32], guard: &[f32]) -> u32 {
    let mut clamped = 0;
    for ((sample, gain), limit) in audio.iter_mut().zip(gains).zip(guard) {
        let y = *sample * gain;
        *sample = if y > *limit {
            clamped += 1;
            *limit
        } else if y < -*limit {
            clamped += 1;
            -*limit
        } else {
            y
        };
    }
    clamped
}

impl Module for Limiter {
    fn prepare(&mut self, config: &ProcessConfig) -> Result<(), DspError> {
        config.check(NAME)?;
        let look_ahead = (config.sample_rate as usize).div_ceil(1000);
        let guard = (look_ahead / 4).min(MAX_GUARD);
        // The two boxes together span look_ahead - guard + 1 samples, and the hold covers them plus the guard.
        let support = look_ahead - guard + 1;
        // Three boxes of lengths o_i + 1 span o1 + o2 + o3 + 1 = support samples, as the two boxes did.
        let first = (BOX_RATIOS[0] * (support - 1) as f64).round() as usize;
        let second = (BOX_RATIOS[1] * (support - 1) as f64).round() as usize;
        let third = support - 1 - first - second;
        let latency = look_ahead + FIR_DELAY;
        let delay = [DelayLine::fixed(latency), DelayLine::fixed(latency)];
        self.prepared = Some(Prepared {
            table: design_detector(),
            history: [History::new(), History::new()],
            carry: [[0.0; 2]; 2],
            delay,
            hold: SlidingMin::new(look_ahead + guard + 2 + (config.sample_rate as f64 * HOLD_MS * 0.001).round() as usize),
            smooth: [BoxFilter::new(first + 1), BoxFilter::new(second + 1), BoxFilter::new(third + 1)],
            gains: vec![1.0; config.max_block],
            guard: vec![0.0; config.max_block],
            guard_delay: DelayLine::fixed(latency),
            limits: [1.0; FIR_DELAY],
            limit_at: 0,
            margin: db_to_gain(DETECTOR_MARGIN_DB),
            latency: latency as u32,
            sample_rate: config.sample_rate,
        });
        self.ceiling_db.prepare(config.sample_rate, CEILING_RAMP_MS);
        self.dual.prepare(config.sample_rate);
        self.update_release();
        self.reset();
        self.processed = false;
        self.lowest_gain = 1.0;
        self.level = 0.0;
        self.events = 0;
        Ok(())
    }

    fn latency_samples(&self) -> u32 {
        self.prepared.as_ref().map_or(0, |prepared| prepared.latency)
    }

    /// Settle table (dsp/CONTRACT.md, Settle): single HOLD_MS, dual AUTO_RELEASE_MS.
    fn settle_samples(&self) -> u32 {
        let ms = if self.release_mode == 1.0 { settle::AUTO_RELEASE_MS } else { HOLD_MS };
        self.prepared.as_ref().map_or(0, |prepared| settle::frames(ms, prepared.sample_rate))
    }

    fn reset(&mut self) {
        self.ceiling_db.snap(self.ceiling_db.target());
        self.restart_at_current();
        self.envelope = 1.0;
        self.dual.reset();
        self.released = 1.0;
        self.last_gain = 1.0;
        if let Some(prepared) = &mut self.prepared {
            for history in &mut prepared.history {
                history.reset();
            }
            prepared.carry = [[0.0; 2]; 2];
            for line in &mut prepared.delay {
                line.reset();
            }
            prepared.guard_delay.reset();
            prepared.limits.fill(self.limit.gain());
            prepared.limit_at = 0;
            prepared.hold.reset();
            for filter in &mut prepared.smooth {
                filter.reset();
            }
        }
    }

    fn params(&self) -> &'static [ParamInfo] {
        &PARAMS
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if !value.is_finite() {
            return;
        }
        match index {
            0 => self.move_ceiling(value.clamp(CEILING_MIN, CEILING_MAX)),
            1 => {
                self.release_ms = value.clamp(RELEASE_MIN, RELEASE_MAX);
                self.update_release();
            }
            2 => self.set_release_mode(value),
            _ => {}
        }
    }

    fn param(&self, index: usize) -> f32 {
        match index {
            0 => self.ceiling_db.target(),
            1 => self.release_ms,
            2 => self.release_mode,
            _ => 0.0,
        }
    }

    fn param_steps(&self, index: usize) -> &'static [f32] {
        if index == 2 { &RELEASE_MODE_STEPS } else { &[] }
    }

    fn param_meta(&self, index: usize) -> ParamMeta {
        match index {
            0 => ParamMeta::new("Ceiling", Unit::Db, Scale::Linear, 1),
            1 => ParamMeta::new("Release", Unit::Ms, Scale::Log, 0),
            _ => ParamMeta { labels: &RELEASE_MODE_LABELS, ..ParamMeta::new("Release mode", Unit::None, Scale::Linear, 0) },
        }
    }

    fn label(&self) -> &'static str {
        "Limiter"
    }

    fn category(&self) -> &'static str {
        "limiter"
    }

    /// "Ceiling": the ceiling mark.
    fn curves(&self, _sample_rate: u32, _channels: usize, _points: usize) -> Vec<Curve> {
        let values = BTreeMap::from([("ceiling_db".to_string(), f64::from(self.ceiling_db.target()))]);
        vec![Curve::Marks { label: "Ceiling".to_string(), values }]
    }

    fn meter(&mut self) -> ModuleMeter {
        if !self.processed {
            return ModuleMeter::NONE;
        }
        let meter = ModuleMeter {
            components: 1,
            gr_max_db: [0.0 - gain_to_db(self.lowest_gain), 0.0],
            gr_now_db: [0.0 - gain_to_db(self.last_gain), 0.0],
            level: self.level,
            state: [if self.last_gain < 1.0 { 2 } else { 0 }, 0],
            events: self.events,
        };
        self.lowest_gain = self.last_gain;
        self.level = 0.0;
        self.events = 0;
        meter
    }

    fn process(&mut self, io: &mut BlockIo<'_>) {
        let Some(mut prepared) = self.prepared.take() else {
            return;
        };
        let max_block = prepared.gains.len();
        let frames = match io.right.as_deref() {
            Some(right) => io.left.len().min(right.len()),
            None => io.left.len(),
        };
        let mut start = 0;
        while start < frames {
            let end = (start + max_block).min(frames);
            let left = &mut io.left[start..end];
            let mut right = io.right.as_deref_mut().map(|r| &mut r[start..end]);
            for i in 0..left.len() {
                left[i] = clean(left[i]);
                let window = prepared.history[0].push(left[i]);
                let mut peak = phase_peak(&prepared.table, window, &mut prepared.carry[0], 0.0);
                if let Some(right) = right.as_deref_mut() {
                    right[i] = clean(right[i]);
                    let window = prepared.history[1].push(right[i]);
                    peak = phase_peak(&prepared.table, window, &mut prepared.carry[1], peak);
                }
                self.level = self.level.max(peak);
                let limit = self.limit.next(&mut self.ceiling_db, limit_of);
                prepared.guard[i] = limit * prepared.margin;
                // The detector is centred on n - FIR_DELAY, whose guard uses that sample's limit: while the ceiling
                // rises it is the lower one (dsp/CONTRACT.md, fix wave, limiter).
                let centred = std::mem::replace(&mut prepared.limits[prepared.limit_at], limit);
                prepared.limit_at = (prepared.limit_at + 1) % FIR_DELAY;
                let limit = limit.min(centred);
                let required = if peak <= limit { 1.0 } else { (limit / peak).max(MIN_GAIN) };
                let held = prepared.hold.push(required);
                let released = self.release_toward(held);
                let first = prepared.smooth[0].next(released);
                let second = prepared.smooth[1].next(first);
                let gain = prepared.smooth[2].next(second).min(1.0);
                prepared.gains[i] = gain;
                self.lowest_gain = self.lowest_gain.min(gain);
            }
            let frames = left.len();
            prepared.guard_delay.process(&mut prepared.guard[..frames]);
            prepared.delay[0].process(left);
            self.events = self.events.saturating_add(apply(left, &prepared.gains, &prepared.guard));
            if let Some(right) = right {
                prepared.delay[1].process(right);
                self.events = self.events.saturating_add(apply(right, &prepared.gains, &prepared.guard));
            }
            self.last_gain = prepared.gains[frames - 1];
            self.processed = true;
            start = end;
        }
        self.prepared = Some(prepared);
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    /// Copies the look-ahead and guard delay lines, the limits of the centred samples, the detector history and
    /// parabolic carry, the box filters with their exact sums, the hold's sliding minimum, the release state (one-pole
    /// value, DualRelease, released gain) and the last applied gain. The ceiling smoother and its limit segments, the
    /// release time and mode stay self's; a source in the other release mode starts self's path from its released gain.
    fn adopt_state(&mut self, from: &dyn Module) -> bool {
        let Some(from) = from.as_any().and_then(|any| any.downcast_ref::<Limiter>()) else {
            return false;
        };
        let (Some(prepared), Some(source)) = (self.prepared.as_mut(), from.prepared.as_ref()) else {
            return false;
        };
        if !prepared.same_sizes(source) {
            return false;
        }
        prepared.copy_from(source);
        self.envelope = from.envelope;
        self.dual.copy_state_from(&from.dual);
        self.released = from.released;
        if self.release_mode != from.release_mode {
            self.start_release_path();
        }
        self.processed = from.processed;
        self.last_gain = from.last_gain;
        true
    }

    fn load_state(&mut self, state: &ParamMap) -> Result<(), DspError> {
        let values = parse_state(NAME, &PARAMS, state)?;
        if let Some(db) = values[0] {
            self.ceiling_db.snap(db.clamp(CEILING_MIN, CEILING_MAX));
            self.restart_at_current();
        }
        if let Some(ms) = values[1] {
            self.release_ms = ms.clamp(RELEASE_MIN, RELEASE_MAX);
            self.update_release();
        }
        if let Some(mode) = values[2] {
            self.set_release_mode(mode.clamp(0.0, 1.0));
        }
        Ok(())
    }
}
