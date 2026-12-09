//! gate module: gate, expander and ducker (dsp/CONTRACT.md, Built-in modules, gate; Shared DSP helpers, Stereo dynamics).
use crate::error::DspError;
use crate::fastmath;
use crate::filters::{Alignment, shape};
use crate::gain_reduction::GainReduction;
use crate::keyfilter::{KEY_PARAMS, KeyFilter, key_param_meta, key_param_steps};
use crate::model::{ParamMap, StereoMode};
use crate::settle;
use crate::module::{
    ALL_STEREO_MODES, BlockIo, Curve as CurveOut, Depends, KeyInput, Module, ModuleMeter, ParamInfo, ParamMeta, ProcessConfig, Scale,
    Unit, curve_axes, nearest_step, parse_state, transfer_curve,
};
use crate::smooth::{SmoothKind, Smoother, db_to_gain};
use crate::modules::compressor::reduction_db;
use crate::stereo::{
    FOCUS_PARAM, FOCUS_STEPS, LINK_PARAM, LINK_RAMP_MS, Routing, aim_weights, focus_of, key_levels, link, routing, stereo_param_meta,
    weighted,
};
use std::collections::BTreeMap;
use crate::window::SlidingMax;

const NAME: &str = "gate";
/// A range, expander threshold, ratio or knee change, and a component's apply weight, move over this long.
const RAMP_MS: f32 = 20.0;
/// The detector holds a peak this long, so a tone down to 40 Hz never dips between its cycles.
const PEAK_HOLD_MS: f64 = 25.0;
const THRESHOLD: usize = 0;
const HYSTERESIS: usize = 1;
const RANGE: usize = 2;
const ATTACK: usize = 3;
const HOLD: usize = 4;
const RELEASE: usize = 5;
const MODE: usize = 6;
const RATIO: usize = 7;
const KNEE: usize = 8;
/// The four key filter params, KEY..KEY + 4, in keyfilter::KEY_PARAMS order.
const KEY: usize = 9;
const LINK: usize = 13;
const FOCUS: usize = 14;
const MODE_STEPS: [f32; 3] = [0.0, 1.0, 2.0];
const MODE_LABELS: [(f32, &str); 3] = [(0.0, "Gate"), (1.0, "Expander"), (2.0, "Ducker")];
/// hysteresis applies to gate and ducker; ratio and knee to the expander.
const HYSTERESIS_MODES: [f32; 2] = [0.0, 2.0];
const EXPANDER_MODE: [f32; 1] = [1.0];
const PARAMS: [ParamInfo; 15] = [
    ParamInfo { name: "threshold_db", min: -80.0, max: 0.0, default: -40.0 },
    ParamInfo { name: "hysteresis_db", min: 0.0, max: 12.0, default: 4.0 },
    ParamInfo { name: "range_db", min: 0.0, max: 90.0, default: 40.0 },
    ParamInfo { name: "attack_ms", min: 0.05, max: 50.0, default: 1.0 },
    ParamInfo { name: "hold_ms", min: 0.0, max: 2000.0, default: 50.0 },
    ParamInfo { name: "release_ms", min: 5.0, max: 4000.0, default: 200.0 },
    ParamInfo { name: "mode", min: 0.0, max: 2.0, default: 0.0 },
    ParamInfo { name: "ratio", min: 1.0, max: 10.0, default: 2.0 },
    ParamInfo { name: "knee_db", min: 0.0, max: 24.0, default: 0.0 },
    KEY_PARAMS[0],
    KEY_PARAMS[1],
    KEY_PARAMS[2],
    KEY_PARAMS[3],
    LINK_PARAM,
    FOCUS_PARAM,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Gate,
    Expander,
    Ducker,
}

fn mode_of(value: f32) -> Mode {
    match nearest_step(&MODE_STEPS, value) as u32 {
        1 => Mode::Expander,
        2 => Mode::Ducker,
        _ => Mode::Gate,
    }
}

/// Samples in the detector's window at this rate.
fn peak_hold_samples(sample_rate: u32) -> usize {
    (PEAK_HOLD_MS * f64::from(sample_rate) / 1000.0 + 0.5) as usize
}

/// The reduction of a gain in dB, +0.0 or positive.
fn reduction_of(gain: f32) -> f32 {
    let db = 0.0 - fastmath::gain_to_db(gain);
    if db > 0.0 { db } else { 0.0 }
}

/// The levels and hold length every machine reads (from the parameters; derived only when one changes).
#[derive(Clone, Copy)]
struct Levels {
    open: f32,
    close: f32,
    hold: u32,
}

/// One open/close state machine with the expander's peak-hold of the same detector.
#[derive(Clone, Copy, Default)]
struct Machine {
    open: bool,
    /// Open, below the close level, hold counting.
    holding: bool,
    hold_left: u32,
    peak: f32,
    peak_left: u32,
}

impl Machine {
    /// One sample. Returns true on a closed-to-open transition.
    fn step(&mut self, detected: f32, levels: Levels, lost: bool) -> bool {
        if detected >= self.peak {
            self.peak = detected;
            self.peak_left = levels.hold;
        } else if self.peak_left > 0 {
            self.peak_left -= 1;
        } else {
            self.peak = detected;
        }
        if detected >= levels.open && !lost {
            let opened = !self.open;
            self.open = true;
            self.holding = false;
            self.hold_left = levels.hold;
            return opened;
        }
        if self.open {
            if detected >= levels.close {
                self.hold_left = levels.hold;
                self.holding = false;
            } else if self.hold_left > 0 {
                self.hold_left -= 1;
                self.holding = true;
            } else {
                self.open = false;
                self.holding = false;
            }
        }
        false
    }

    fn close(&mut self) {
        self.open = false;
        self.holding = false;
        self.hold_left = 0;
    }

    /// Meter state: 0 closed, 1 open and holding, 2 open.
    fn state(&self) -> u8 {
        match (self.open, self.holding) {
            (false, _) => 0,
            (true, true) => 1,
            (true, false) => 2,
        }
    }
}

/// The values the expander reads this sample (smoothed).
#[derive(Clone, Copy)]
struct Curve {
    range: f32,
    threshold: f32,
    ratio: f32,
    knee: f32,
}

/// The wanted reduction of one machine in dB.
fn wanted(mode: Mode, machine: &Machine, curve: Curve) -> f32 {
    match mode {
        Mode::Gate => {
            if machine.open {
                0.0
            } else {
                curve.range
            }
        }
        Mode::Ducker => {
            if machine.open {
                curve.range
            } else {
                0.0
            }
        }
        // The compressor's knee mirrored: the dB under threshold is its dB over, the slope ratio - 1.
        Mode::Expander => reduction_db(curve.threshold, fastmath::gain_to_db(machine.peak), curve.ratio - 1.0, curve.knee)
            .min(curve.range)
            .max(0.0),
    }
}

/// Clean gate, expander and ducker: per component a 25 ms sliding-maximum detector after the key filter, an
/// open/close machine with hold (open and close levels in the linear domain) and a GainReduction; stereo modes,
/// link and focus by the shared Stereo dynamics algorithm.
pub struct Gate {
    sample_rate: u32,
    values: [f32; 15],
    mode: Mode,
    range: Smoother,
    threshold: Smoother,
    ratio: Smoother,
    knee: Smoother,
    link: Smoother,
    /// The apply weight of each component (Stereo dynamics step 6).
    weights: [Smoother; 2],
    reducers: [GainReduction; 2],
    detectors: [SlidingMax; 2],
    /// One machine per component, then the linked machine on max(det_0, det_1).
    machines: [Machine; 3],
    key_filter: KeyFilter,
    levels: Levels,
    channels: usize,
    stereo: StereoMode,
    routing: Routing,
    key_lost: bool,
    /// The meter span: set once a block was processed since prepare.
    processed: bool,
    gr_max: [f32; 2],
    gr_now: [f32; 2],
    level: f32,
    state: [u8; 2],
    events: u32,
}

impl Gate {
    pub fn new() -> Self {
        let values = PARAMS.map(|info| info.default);
        let linear = |value: f32| Smoother::new(SmoothKind::Linear, value);
        let mut gate = Self {
            sample_rate: 48_000,
            values,
            mode: Mode::Gate,
            range: linear(PARAMS[RANGE].default),
            threshold: linear(PARAMS[THRESHOLD].default),
            ratio: linear(PARAMS[RATIO].default),
            knee: linear(PARAMS[KNEE].default),
            link: linear(LINK_PARAM.default / 100.0),
            weights: [linear(1.0), linear(0.0)],
            reducers: [GainReduction::new(), GainReduction::new()],
            detectors: [SlidingMax::new(peak_hold_samples(48_000)), SlidingMax::new(peak_hold_samples(48_000))],
            machines: [Machine::default(); 3],
            key_filter: KeyFilter::new(),
            levels: Levels { open: 0.0, close: 0.0, hold: 0 },
            channels: 1,
            stereo: StereoMode::Linked,
            routing: routing(1, StereoMode::Linked, focus_of(FOCUS_PARAM.default)),
            key_lost: false,
            processed: false,
            gr_max: [0.0; 2],
            gr_now: [0.0; 2],
            level: 0.0,
            state: [0; 2],
            events: 0,
        };
        gate.derive();
        gate.route();
        gate.configure(true);
        gate.reset();
        gate
    }

    /// Levels and hold length from the parameters. Audio-safe, and only runs when a parameter changes.
    fn derive(&mut self) {
        let threshold = self.values[THRESHOLD];
        self.levels = Levels {
            open: db_to_gain(threshold),
            close: db_to_gain(threshold - self.values[HYSTERESIS]),
            hold: (self.values[HOLD] * self.sample_rate as f32 / 1000.0).round() as u32,
        };
    }

    /// The routing of the current focus; each apply weight heads for 1.0 (applied) or 0.0.
    fn route(&mut self) {
        self.routing = routing(self.channels, self.stereo, focus_of(self.values[FOCUS]));
        aim_weights(&mut self.weights, self.routing.apply, false);
    }

    /// Each reducer's times for the mode. A component whose key is lost or that is not applied eases to no reduction
    /// as a lost key does (gate: open over release_ms; expander: release both ways). set_times runs libm, so it runs
    /// only when `times` is true (a parameter, the mode, or, in expander mode, the key or focus changed);
    /// set_open_ramp has no libm and runs every time.
    fn configure(&mut self, times: bool) {
        let (attack, release) = (self.values[ATTACK], self.values[RELEASE]);
        for (c, reducer) in self.reducers.iter_mut().enumerate() {
            let quiet = self.key_lost || !self.routing.apply[c];
            match self.mode {
                // Gate release is CLOSING, GainReduction's one-pole attack; gate attack is OPENING, its open slew.
                Mode::Gate => {
                    if times {
                        reducer.set_times(release, release);
                    }
                    reducer.set_open_ramp(Some(if quiet { release } else { attack }));
                }
                // Closing (more reduction) is release; opening is attack.
                Mode::Expander => {
                    reducer.set_open_ramp(None);
                    if times {
                        reducer.set_times(release, if quiet { release } else { attack });
                    }
                }
                Mode::Ducker => {
                    reducer.set_open_ramp(None);
                    if times {
                        reducer.set_times(attack, release);
                    }
                }
            }
        }
    }

    /// Where each reducer starts after reset and prepare: closed at the range target in gate and expander modes,
    /// no reduction in ducker mode or for a component that is not applied.
    fn reset_reducers(&mut self) {
        let closed = if self.mode == Mode::Ducker { 0.0 } else { self.range.target() };
        for (reducer, applied) in self.reducers.iter_mut().zip(self.routing.apply) {
            reducer.reset_to(if applied { closed } else { 0.0 });
        }
    }

    fn store(&mut self, index: usize, value: f32, snap: bool) {
        if (KEY..KEY + 4).contains(&index) {
            if snap {
                self.key_filter.load_param(index - KEY, value);
            } else {
                self.key_filter.set_param(index - KEY, value);
            }
            return;
        }
        let info = PARAMS[index];
        let value = nearest_step(self.param_steps(index), value.clamp(info.min, info.max));
        self.values[index] = value;
        let smoother = match index {
            RANGE => Some((&mut self.range, value)),
            THRESHOLD => Some((&mut self.threshold, value)),
            RATIO => Some((&mut self.ratio, value)),
            KNEE => Some((&mut self.knee, value)),
            LINK => Some((&mut self.link, value / 100.0)),
            _ => None,
        };
        if let Some((smoother, target)) = smoother {
            if snap {
                smoother.snap(target);
            } else {
                smoother.set_target(target);
            }
        }
        match index {
            THRESHOLD | HYSTERESIS | HOLD => self.derive(),
            ATTACK | RELEASE => self.configure(true),
            MODE => {
                let mode = mode_of(value);
                if mode != self.mode {
                    self.mode = mode;
                    self.configure(true);
                }
            }
            FOCUS => {
                let apply = self.routing.apply;
                self.route();
                if apply != self.routing.apply {
                    self.configure(self.mode == Mode::Expander);
                }
            }
            _ => {}
        }
    }

    /// The end of a block: the meter span takes this block's reductions, level, states and opens.
    fn end_block(&mut self, min_gain: [f32; 2], level: f32, events: u32) {
        self.processed = true;
        for c in 0..2 {
            if c < self.routing.components {
                let now = self.reducers[c].reduction_db();
                self.gr_now[c] = if now > 0.0 { now } else { 0.0 };
                self.gr_max[c] = self.gr_max[c].max(reduction_of(min_gain[c]));
                self.state[c] = if self.routing.apply[c] { self.machines[c].state() } else { 0 };
            } else {
                self.gr_now[c] = 0.0;
                self.gr_max[c] = 0.0;
                self.state[c] = 0;
            }
        }
        self.level = self.level.max(level);
        self.events = self.events.saturating_add(events);
    }
}

impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for Gate {
    fn prepare(&mut self, config: &ProcessConfig) -> Result<(), DspError> {
        config.check(NAME)?;
        self.sample_rate = config.sample_rate;
        self.channels = config.channels;
        self.stereo = config.stereo;
        for smoother in [&mut self.range, &mut self.threshold, &mut self.ratio, &mut self.knee] {
            smoother.prepare(config.sample_rate, RAMP_MS);
        }
        self.link.prepare(config.sample_rate, LINK_RAMP_MS);
        for weight in &mut self.weights {
            weight.prepare(config.sample_rate, RAMP_MS);
        }
        for reducer in &mut self.reducers {
            reducer.prepare(config.sample_rate);
        }
        self.detectors = [SlidingMax::new(peak_hold_samples(config.sample_rate)), SlidingMax::new(peak_hold_samples(config.sample_rate))];
        self.key_filter.prepare(config.sample_rate);
        self.derive();
        self.route();
        self.configure(true);
        self.reset();
        self.processed = false;
        self.gr_max = [0.0; 2];
        self.gr_now = [0.0; 2];
        self.level = 0.0;
        self.state = [0; 2];
        self.events = 0;
        Ok(())
    }

    fn latency_samples(&self) -> u32 {
        0
    }

    /// Settle table (dsp/CONTRACT.md, Settle): gate mode attack + key_ring; expander and ducker reducer_ms(attack,
    /// release, range_db) + key_ring, key_ring being the ring of both key filter sides (Butterworth) at their targets.
    fn settle_samples(&self) -> u32 {
        let attack = f64::from(self.values[ATTACK]);
        let dynamics = match self.mode {
            Mode::Gate => attack,
            Mode::Expander | Mode::Ducker => settle::reducer_ms(attack, f64::from(self.values[RELEASE]), f64::from(self.values[RANGE])),
        };
        let ring = |slope: usize, hz: usize| {
            let filter = &self.key_filter;
            settle::ring_ms(&shape(filter.param(slope), Alignment::Butterworth), f64::from(filter.param(hz)), self.sample_rate)
        };
        settle::frames(dynamics + ring(1, 0) + ring(3, 2), self.sample_rate)
    }

    /// As after endless silence on a present key: every machine closed, detectors and peak-holds empty, hold 0, each
    /// reducer at its reset value.
    fn reset(&mut self) {
        for smoother in [&mut self.range, &mut self.threshold, &mut self.ratio, &mut self.knee, &mut self.link] {
            smoother.snap(smoother.target());
        }
        for weight in &mut self.weights {
            weight.snap(weight.target());
        }
        self.reset_reducers();
        for detector in &mut self.detectors {
            detector.reset();
        }
        self.machines = [Machine::default(); 3];
        self.key_filter.reset();
        if self.key_lost {
            self.key_lost = false;
            self.configure(self.mode == Mode::Expander);
        }
    }

    fn params(&self) -> &'static [ParamInfo] {
        &PARAMS
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if index < PARAMS.len() && value.is_finite() {
            self.store(index, value, false);
        }
    }

    fn param(&self, index: usize) -> f32 {
        match index {
            RANGE => self.range.target(),
            KEY..=12 => self.key_filter.param(index - KEY),
            _ => self.values.get(index).copied().unwrap_or(0.0),
        }
    }

    fn param_steps(&self, index: usize) -> &'static [f32] {
        match index {
            MODE => &MODE_STEPS,
            KEY..=12 => key_param_steps(index - KEY),
            FOCUS => &FOCUS_STEPS,
            _ => &[],
        }
    }

    fn stereo_modes(&self) -> &'static [StereoMode] {
        &ALL_STEREO_MODES
    }

    fn param_meta(&self, index: usize) -> ParamMeta {
        let mode = |values: &'static [f32]| Some(Depends { param: PARAMS[MODE].name, values });
        match index {
            THRESHOLD => ParamMeta::new("Threshold", Unit::Db, Scale::Linear, 1),
            HYSTERESIS => ParamMeta { depends: mode(&HYSTERESIS_MODES), ..ParamMeta::new("Hysteresis", Unit::Db, Scale::Linear, 1) },
            RANGE => ParamMeta::new("Range", Unit::Db, Scale::Linear, 1),
            ATTACK => ParamMeta::new("Attack", Unit::Ms, Scale::Log, 2),
            HOLD => ParamMeta::new("Hold", Unit::Ms, Scale::Linear, 0),
            RELEASE => ParamMeta::new("Release", Unit::Ms, Scale::Log, 0),
            MODE => ParamMeta { labels: &MODE_LABELS, ..ParamMeta::new("Mode", Unit::None, Scale::Linear, 0) },
            RATIO => ParamMeta { depends: mode(&EXPANDER_MODE), ..ParamMeta::new("Ratio", Unit::Ratio, Scale::Log, 1) },
            KNEE => ParamMeta { depends: mode(&EXPANDER_MODE), ..ParamMeta::new("Knee", Unit::Db, Scale::Linear, 1) },
            KEY..=12 => key_param_meta(index - KEY),
            _ => stereo_param_meta(index - LINK),
        }
    }

    fn label(&self) -> &'static str {
        "Gate"
    }

    fn category(&self) -> &'static str {
        "dynamics"
    }

    /// Expander: "Static" transfer (the expander's reduction with knee, ratio and range). Gate and ducker: "Levels" marks
    /// (open_db, close_db, range_db). Then the "Key filter" response when either key slope is on.
    fn curves(&self, sample_rate: u32, _channels: usize, points: usize) -> Vec<CurveOut> {
        let (freq_hz, in_db) = curve_axes(sample_rate, points);
        let value = |index: usize| f64::from(self.param(index));
        let mut curves = Vec::new();
        if mode_of(self.param(MODE)) == Mode::Expander {
            let (threshold, slope, knee, range) = (self.param(THRESHOLD), self.param(RATIO) - 1.0, self.param(KNEE), self.param(RANGE));
            curves.push(transfer_curve("Static", &in_db, |x| {
                x - f64::from(reduction_db(threshold, x as f32, slope, knee).min(range).max(0.0))
            }));
        } else {
            let values = BTreeMap::from([
                ("open_db".to_string(), value(THRESHOLD)),
                ("close_db".to_string(), value(THRESHOLD) - value(HYSTERESIS)),
                ("range_db".to_string(), value(RANGE)),
            ]);
            curves.push(CurveOut::Marks { label: "Levels".to_string(), values });
        }
        curves.extend(self.key_filter.curve(sample_rate, &freq_hz));
        curves
    }

    fn process(&mut self, io: &mut BlockIo<'_>) {
        let key = io.key;
        let lost = matches!(key, KeyInput::Lost);
        if lost != self.key_lost {
            self.key_lost = lost;
            self.configure(self.mode == Mode::Expander);
        }
        if lost {
            for machine in &mut self.machines {
                machine.close();
            }
        }
        let route = self.routing;
        let mode = self.mode;
        let levels = self.levels;
        let detected = route.detected();
        let mut min_gain = [1.0f32; 2];
        let mut block_level = 0.0f32;
        let mut events = 0u32;
        let frames = io.left.len();
        let mut right = io.right.as_deref_mut();
        let count = if right.is_some() { 2 } else { 1 };
        for i in 0..frames {
            let amount = self.link.next();
            let weights = [self.weights[0].next(), self.weights[1].next()];
            let curve =
                Curve { range: self.range.next(), threshold: self.threshold.next(), ratio: self.ratio.next(), knee: self.knee.next() };
            let l = io.left[i];
            let r = right.as_deref().and_then(|r| r.get(i)).copied().unwrap_or(0.0);
            // The key filter runs every sample whatever the focus.
            let lvl = key_levels(key, &mut self.key_filter, route.split(l, r), count, i);
            if route.components == 1 {
                // Linked or mono: one detector on the louder channel, one machine, one gain on both channels.
                let det = self.detectors[0].push(lvl[0].max(lvl[1]));
                if self.machines[0].step(det, levels, lost) {
                    events += 1;
                }
                block_level = block_level.max(det);
                let gain = self.reducers[0].next(wanted(mode, &self.machines[0], curve), lost);
                min_gain[0] = min_gain[0].min(gain);
                let gain = weighted(weights[0], gain);
                route.write(&mut io.left[i], right.as_deref_mut().and_then(|r| r.get_mut(i)), l, r, [gain; 2]);
                continue;
            }
            let det = [self.detectors[0].push(lvl[0]), self.detectors[1].push(lvl[1])];
            for c in 0..2 {
                if self.machines[c].step(det[route.source[c]], levels, lost) && route.apply[c] {
                    events += 1;
                }
                if detected[c] {
                    block_level = block_level.max(det[c]);
                }
            }
            self.machines[2].step(det[0].max(det[1]), levels, lost);
            let linked = if route.linkable { wanted(mode, &self.machines[2], curve) } else { 0.0 };
            let mut gains = [1.0f32; 2];
            for c in 0..2 {
                let w = if !route.apply[c] {
                    0.0
                } else if route.linkable {
                    link(wanted(mode, &self.machines[c], curve), linked, amount)
                } else {
                    wanted(mode, &self.machines[c], curve)
                };
                let gain = self.reducers[c].next(w, lost);
                min_gain[c] = min_gain[c].min(gain);
                gains[c] = weighted(weights[c], gain);
            }
            route.write(&mut io.left[i], right.as_deref_mut().and_then(|r| r.get_mut(i)), l, r, gains);
        }
        self.end_block(min_gain, block_level, events);
    }

    fn load_state(&mut self, state: &ParamMap) -> Result<(), DspError> {
        let values = parse_state(NAME, &PARAMS, state)?;
        let reset = values[RANGE].is_some() || values[MODE].is_some();
        for (index, value) in values.into_iter().enumerate() {
            if let Some(value) = value {
                self.store(index, value, true);
            }
        }
        for weight in &mut self.weights {
            weight.snap(weight.target());
        }
        // A loaded range or mode applies at once: a closed gate sits at it, as it would after endless silence.
        if reset && self.machines.iter().all(|m| !m.open) && !self.key_lost {
            self.reset_reducers();
        }
        Ok(())
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    /// Copies the detector windows, the machines (the linked one included) with their peak-holds and hold counts, the
    /// reducers and the key filter's cascades; the meter continues from from's last sample with a new span. Params,
    /// smoothers, the reducers' times and the key-lost flag stay self's (process reconfigures on the next block's key).
    /// False, nothing changed, for another type, another window size, or a key filter that refuses (a change running
    /// or wanted in either, or from's corner still moving).
    fn adopt_state(&mut self, from: &dyn Module) -> bool {
        let Some(from) = from.as_any().and_then(|any| any.downcast_ref::<Gate>()) else {
            return false;
        };
        if self.detectors.iter().zip(&from.detectors).any(|(mine, theirs)| mine.capacity() != theirs.capacity()) {
            return false;
        }
        // The key filter checks everything else and copies only when it can; nothing below can fail.
        if !self.key_filter.copy_state_from(&from.key_filter) {
            return false;
        }
        for (mine, theirs) in self.detectors.iter_mut().zip(&from.detectors) {
            // Equal capacities were checked above, so this copies.
            let _ = mine.copy_from(theirs);
        }
        self.machines = from.machines;
        for (mine, theirs) in self.reducers.iter_mut().zip(&from.reducers) {
            mine.copy_state_from(theirs);
        }
        self.processed = from.processed;
        self.gr_now = from.gr_now;
        self.state = from.state;
        self.gr_max = from.gr_now;
        self.level = 0.0;
        self.events = 0;
        true
    }

    fn meter(&mut self) -> ModuleMeter {
        if !self.processed {
            return ModuleMeter::NONE;
        }
        let meter = ModuleMeter {
            components: self.routing.components as u8,
            gr_max_db: self.gr_max,
            gr_now_db: self.gr_now,
            level: self.level,
            state: self.state,
            events: self.events,
        };
        self.gr_max = self.gr_now;
        self.level = 0.0;
        self.events = 0;
        meter
    }
}
