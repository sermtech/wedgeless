//! compressor module (dsp/CONTRACT.md, Built-in modules: compressor).
use crate::error::DspError;
use crate::fastmath::{self, gain_to_db};
use crate::filters::{Alignment, shape};
use crate::gain_reduction::{DualRelease, GainReduction};
use crate::keyfilter::{KEY_PARAMS, KeyFilter, key_param_meta, key_param_steps};
use crate::model::{ParamMap, StereoMode};
use crate::module::{
    ALL_STEREO_MODES, BlockIo, Curve, Depends, KeyInput, Module, ModuleMeter, ParamInfo, ParamMeta, ProcessConfig, Scale, Unit, curve_axes,
    nearest_step, parse_state, transfer_curve,
};
use crate::settle;
use crate::smooth::{GAIN_SEGMENT, SmoothKind, Smoother, db_to_gain};
use crate::stereo::{
    FOCUS_PARAM, FOCUS_STEPS, Focus, LINK_PARAM, LINK_RAMP_MS, Routing, aim_weights, focus_of, key_levels, link, routing, stereo_param_meta,
    weighted,
};

const NAME: &str = "compressor";
/// Threshold, ratio, knee, makeup, range, detector, mix and the apply weights move over this long, so a parameter
/// change never steps the gain.
const RAMP_MS: f32 = 20.0;
const THRESHOLD: usize = 0;
const RATIO: usize = 1;
const KNEE: usize = 2;
const ATTACK: usize = 3;
const RELEASE: usize = 4;
const MAKEUP: usize = 5;
const RANGE: usize = 6;
const HOLD: usize = 7;
const DETECTOR: usize = 8;
const RMS_MS: usize = 9;
const RELEASE_MODE: usize = 10;
const MIX: usize = 11;
/// sc_hp_hz, sc_hp_slope, sc_lp_hz, sc_lp_slope: KEY_PARAMS in order from here.
const KEY: usize = 12;
const LINK: usize = 16;
const FOCUS: usize = 17;
const PARAMS: [ParamInfo; 18] = [
    ParamInfo { name: "threshold_db", min: -60.0, max: 0.0, default: -18.0 },
    ParamInfo { name: "ratio", min: 1.0, max: 100.0, default: 3.0 },
    ParamInfo { name: "knee_db", min: 0.0, max: 24.0, default: 6.0 },
    ParamInfo { name: "attack_ms", min: 0.1, max: 200.0, default: 10.0 },
    ParamInfo { name: "release_ms", min: 5.0, max: 2000.0, default: 120.0 },
    ParamInfo { name: "makeup_db", min: 0.0, max: 24.0, default: 0.0 },
    ParamInfo { name: "range_db", min: 0.0, max: 60.0, default: 60.0 },
    ParamInfo { name: "hold_ms", min: 0.0, max: 500.0, default: 0.0 },
    ParamInfo { name: "detector", min: 0.0, max: 1.0, default: 0.0 },
    ParamInfo { name: "rms_ms", min: 1.0, max: 100.0, default: 25.0 },
    ParamInfo { name: "release_mode", min: 0.0, max: 1.0, default: 0.0 },
    ParamInfo { name: "mix_pct", min: 0.0, max: 100.0, default: 100.0 },
    KEY_PARAMS[0],
    KEY_PARAMS[1],
    KEY_PARAMS[2],
    KEY_PARAMS[3],
    LINK_PARAM,
    FOCUS_PARAM,
];
const FLAVORS: [&str; 1] = ["clean"];
/// detector (0 peak, 1 rms) and release_mode (0 manual, 1 auto).
const SWITCH_STEPS: [f32; 2] = [0.0, 1.0];
const DETECTOR_LABELS: [(f32, &str); 2] = [(0.0, "Peak"), (1.0, "RMS")];
const RELEASE_MODE_LABELS: [(f32, &str); 2] = [(0.0, "Manual"), (1.0, "Auto")];
const RATIO_LABELS: [(f32, &str); 1] = [(100.0, "inf")];
/// rms_ms applies while the detector is RMS.
const RMS_DETECTOR: [f32; 1] = [1.0];
/// The longest rms window, ms: the ring capacity is its samples + 1.
const MAX_RMS_MS: f32 = 100.0;
/// The scale of an rms ring entry: q = level^2 * 2^39, truncated; level capped at 16.
const RMS_SCALE: f64 = (1u64 << 39) as f64;
const RMS_MAX_LEVEL: f32 = 16.0;
/// A component reports state 2 (reducing) from this reduction on.
const ACTIVE_DB: f32 = 0.001;

/// The slope of the static curve above the knee: dB of reduction per dB over threshold; exactly 1 at ratio 100.
fn slope_of(ratio: f32) -> f32 {
    if ratio >= 100.0 { 1.0 } else { 1.0 - 1.0 / ratio }
}

/// The standard quadratic soft knee (Giannoulis, Massberg and Reiss): dB of reduction for an input level in dB.
/// The reduction is linear in the slope s = 1 - 1/ratio, which is why the slope is what moves.
pub(crate) fn reduction_db(level_db: f32, threshold_db: f32, slope: f32, knee_db: f32) -> f32 {
    let over = level_db - threshold_db;
    if 2.0 * over < -knee_db {
        0.0
    } else if knee_db > 0.0 && 2.0 * over.abs() <= knee_db {
        let into_knee = over + knee_db / 2.0;
        slope * into_knee * into_knee / (2.0 * knee_db)
    } else {
        slope * over
    }
}

/// The allowed values of a param, ascending; empty for a continuous one.
fn steps(index: usize) -> &'static [f32] {
    match index {
        DETECTOR | RELEASE_MODE => &SWITCH_STEPS,
        FOCUS => &FOCUS_STEPS,
        KEY..=15 => key_param_steps(index - KEY),
        _ => &[],
    }
}

/// max(1, round(ms * fs / 1000)) samples, rounded without libm (audio-safe).
fn samples(ms: f32, sample_rate: u32) -> usize {
    ((f64::from(ms) * f64::from(sample_rate) / 1000.0 + 0.5) as usize).max(1)
}

/// A reduction for the meter: finite and +0.0 or positive.
fn clean_db(db: f32) -> f32 {
    if db > 0.0 && db.is_finite() { db } else { 0.0 }
}

/// Peak hold with a timer, O(1) per sample (the compressor's own rule): a value at or above the held one, or a run-out
/// timer, takes over and restarts the timer; len 0 passes every value through.
#[derive(Clone, Copy, Debug, Default)]
struct Hold {
    held: f32,
    timer: usize,
}

impl Hold {
    fn next(&mut self, value: f32, len: usize) -> f32 {
        self.timer = self.timer.min(len);
        if value >= self.held || self.timer == 0 {
            self.held = value;
            self.timer = len;
        } else {
            self.timer -= 1;
        }
        self.held
    }
}

/// The exact sliding mean square of one detection source: a ring of integer q-values and the integer sum of the
/// last `len` of them, so the sum of a window of silence is exactly 0.
struct Rms {
    ring: Vec<i64>,
    head: usize,
    len: usize,
    sum: i64,
}

impl Rms {
    /// Control thread, allocates.
    fn new(sample_rate: u32) -> Self {
        Self { ring: vec![0; samples(MAX_RMS_MS, sample_rate) + 1], head: 0, len: 1, sum: 0 }
    }

    fn clear(&mut self, len: usize) {
        self.ring.fill(0);
        self.head = 0;
        self.len = len;
        self.sum = 0;
    }

    /// Audio-safe. Adds a level; the window moves one sample toward `target` (growing: none removed; shrinking: the
    /// two oldest removed; equal: the oldest removed).
    fn push(&mut self, level: f32, target: usize) {
        let capacity = self.ring.len();
        let v = f64::from(level.min(RMS_MAX_LEVEL));
        let q = (v * v * RMS_SCALE) as i64;
        self.ring[self.head] = q;
        self.head = (self.head + 1) % capacity;
        self.sum += q;
        // The window now holds len + 1 values; the oldest of them is len + 1 back from the head.
        let oldest = (self.head + capacity - self.len - 1) % capacity;
        if self.len < target {
            self.len += 1;
        } else {
            self.sum -= self.ring[oldest];
            if self.len > target {
                self.sum -= self.ring[(oldest + 1) % capacity];
                self.len -= 1;
            }
        }
    }

    /// sqrt(2 S / (N 2^39)): sine-referenced, so a steady sine of peak A reads A.
    fn level(&self) -> f32 {
        (2.0 * self.sum as f64 / (self.len as f64 * RMS_SCALE)).sqrt() as f32
    }
}

/// Clean feed-forward VCA-style compressor, stereo-aware (dsp/CONTRACT.md, Stereo dynamics). Every sample each
/// component's wanted reduction comes from its detection source's key level through fastmath; a per-component hold
/// and GainReduction (manual) or DualRelease (auto) move its gain. Threshold, knee and range (linear in dB) and the
/// slope (linear in s = 1 - 1/ratio) advance every sample; makeup is a smoothed gain that follows the GAIN_SEGMENT rule.
pub struct Compressor {
    values: [f32; 18],
    sample_rate: u32,
    channels: usize,
    stereo: StereoMode,
    routing: Routing,
    threshold: Smoother,
    slope: Smoother,
    knee: Smoother,
    makeup: Smoother,
    range: Smoother,
    /// 0.0 peak .. 1.0 rms: the detector crossfade.
    detector: Smoother,
    /// mix_pct / 100 and link_pct / 100.
    mix: Smoother,
    link: Smoother,
    /// The apply weight e_c of each component: toward 1.0 while it is applied, 0.0 while not.
    apply: [Smoother; 2],
    key: KeyFilter,
    rms: [Rms; 2],
    rms_len: usize,
    hold: [Hold; 2],
    hold_len: usize,
    manual: [GainReduction; 2],
    dual: [DualRelease; 2],
    auto: bool,
    /// Samples into the running makeup segment.
    pos: usize,
    /// Makeup gain now, the dB it was converted from, its per-sample step, and where the segment ends.
    makeup_gain: f32,
    makeup_db: f32,
    makeup_step: f32,
    end_gain: f32,
    end_db: f32,
    /// The meter span: components of the last process call (0 before any), each component's reducer gain at the
    /// last sample and its smallest gain in the span, and the largest detector level in dB.
    meter_components: u8,
    gain_now: [f32; 2],
    gain_min: [f32; 2],
    level_db: f32,
}

impl Compressor {
    pub fn new() -> Self {
        let values = PARAMS.map(|info| info.default);
        let linear = |value: f32| Smoother::new(SmoothKind::Linear, value);
        let mut compressor = Self {
            values,
            sample_rate: 48_000,
            channels: 1,
            stereo: StereoMode::Linked,
            routing: routing(1, StereoMode::Linked, Focus::Both),
            threshold: linear(PARAMS[THRESHOLD].default),
            slope: linear(slope_of(PARAMS[RATIO].default)),
            knee: linear(PARAMS[KNEE].default),
            makeup: linear(PARAMS[MAKEUP].default),
            range: linear(PARAMS[RANGE].default),
            detector: linear(PARAMS[DETECTOR].default),
            mix: linear(PARAMS[MIX].default / 100.0),
            link: linear(PARAMS[LINK].default / 100.0),
            apply: [linear(1.0), linear(0.0)],
            key: KeyFilter::new(),
            rms: [Rms::new(48_000), Rms::new(48_000)],
            rms_len: 1,
            hold: [Hold::default(); 2],
            hold_len: 0,
            manual: [GainReduction::new(), GainReduction::new()],
            dual: [DualRelease::new(), DualRelease::new()],
            auto: false,
            pos: 0,
            makeup_gain: 1.0,
            makeup_db: 0.0,
            makeup_step: 0.0,
            end_gain: 1.0,
            end_db: 0.0,
            meter_components: 0,
            gain_now: [1.0; 2],
            gain_min: [1.0; 2],
            level_db: f32::NEG_INFINITY,
        };
        compressor.apply_rate_values();
        compressor.apply_times();
        compressor.reset();
        compressor
    }

    fn apply_times(&mut self) {
        let (attack, release) = (self.values[ATTACK], self.values[RELEASE]);
        for reducer in &mut self.manual {
            reducer.set_times(attack, release);
        }
        for reducer in &mut self.dual {
            reducer.set_times(attack, release);
        }
    }

    /// The hold length and the rms window target, from their ms and the sample rate.
    fn apply_rate_values(&mut self) {
        self.hold_len = if self.values[HOLD] > 0.0 {
            (f64::from(self.values[HOLD]) * f64::from(self.sample_rate) / 1000.0 + 0.5) as usize
        } else {
            0
        };
        self.rms_len = samples(self.values[RMS_MS], self.sample_rate);
    }

    /// After a snap or reset: no running segment, makeup sits exactly at its smoother's level.
    fn restart_at_current(&mut self) {
        self.pos = 0;
        self.makeup_db = self.makeup.current();
        self.makeup_gain = db_to_gain(self.makeup_db);
        self.makeup_step = 0.0;
        self.end_gain = self.makeup_gain;
        self.end_db = self.makeup_db;
    }

    /// Start of a makeup segment: where makeup ends.
    fn start_segment(&mut self) {
        self.end_db = self.makeup.advance_segment();
        if self.end_db != self.makeup_db {
            self.end_gain = db_to_gain(self.end_db);
            self.makeup_step = (self.end_gain - self.makeup_gain) / GAIN_SEGMENT as f32;
        } else {
            self.end_gain = self.makeup_gain;
            self.makeup_step = 0.0;
        }
    }

    /// The release mode: the reducer taking over starts at the current reduction of the one leaving, with no step.
    fn set_auto(&mut self, auto: bool) {
        if auto == self.auto {
            return;
        }
        for c in 0..2 {
            if auto {
                self.dual[c].reset_to(self.manual[c].reduction_db());
            } else {
                self.manual[c].reset_to(self.dual[c].reduction_db());
            }
        }
        self.auto = auto;
    }

    fn store(&mut self, index: usize, value: f32, snap: bool) {
        let value = nearest_step(steps(index), value.clamp(PARAMS[index].min, PARAMS[index].max));
        self.values[index] = value;
        let (smoother, target) = match index {
            THRESHOLD => (&mut self.threshold, value),
            RATIO => (&mut self.slope, slope_of(value)),
            KNEE => (&mut self.knee, value),
            MAKEUP => (&mut self.makeup, value),
            RANGE => (&mut self.range, value),
            DETECTOR => (&mut self.detector, value),
            MIX => (&mut self.mix, value / 100.0),
            LINK => (&mut self.link, value / 100.0),
            ATTACK | RELEASE => {
                self.apply_times();
                return;
            }
            HOLD | RMS_MS => {
                self.apply_rate_values();
                return;
            }
            RELEASE_MODE => {
                self.set_auto(value == 1.0);
                return;
            }
            FOCUS => {
                self.routing = routing(self.channels, self.stereo, focus_of(value));
                aim_weights(&mut self.apply, self.routing.apply, snap);
                return;
            }
            _ => {
                if snap {
                    self.key.load_param(index - KEY, value);
                } else {
                    self.key.set_param(index - KEY, value);
                }
                return;
            }
        };
        // A new target restarts the 20 ms move from the current value (Smoother::set_target).
        if snap {
            smoother.snap(target);
        } else {
            smoother.set_target(target);
        }
    }

    fn smoothers(&mut self) -> [&mut Smoother; 10] {
        let [a0, a1] = &mut self.apply;
        [
            &mut self.threshold,
            &mut self.slope,
            &mut self.knee,
            &mut self.makeup,
            &mut self.range,
            &mut self.detector,
            &mut self.mix,
            &mut self.link,
            a0,
            a1,
        ]
    }
}

impl Default for Compressor {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for Compressor {
    fn prepare(&mut self, config: &ProcessConfig) -> Result<(), DspError> {
        config.check(NAME)?;
        self.sample_rate = config.sample_rate;
        self.channels = config.channels;
        self.stereo = config.stereo;
        self.routing = routing(self.channels, self.stereo, focus_of(self.values[FOCUS]));
        for smoother in self.smoothers() {
            smoother.prepare(config.sample_rate, RAMP_MS);
        }
        self.link.prepare(config.sample_rate, LINK_RAMP_MS);
        self.key.prepare(config.sample_rate);
        if self.rms[0].ring.len() != samples(MAX_RMS_MS, config.sample_rate) + 1 {
            self.rms = [Rms::new(config.sample_rate), Rms::new(config.sample_rate)];
        }
        for reducer in &mut self.manual {
            reducer.prepare(config.sample_rate);
        }
        for reducer in &mut self.dual {
            reducer.prepare(config.sample_rate);
        }
        self.apply_rate_values();
        self.apply_times();
        self.meter_components = 0;
        self.reset();
        Ok(())
    }

    fn latency_samples(&self) -> u32 {
        0
    }

    /// The Settle table (dsp/CONTRACT.md, Settle): reducer_ms(attack, release, range_db) + (rms ? rms_ms : 0) + hold_ms + key_ring
    /// + (auto ? AUTO_RELEASE_MS : 0), from the parameter targets.
    fn settle_samples(&self) -> u32 {
        let value = |index: usize| f64::from(self.values[index]);
        let rms = if self.values[DETECTOR] == 1.0 { value(RMS_MS) } else { 0.0 };
        let auto = if self.values[RELEASE_MODE] == 1.0 { settle::AUTO_RELEASE_MS } else { 0.0 };
        let ring = |slope: usize, hz: usize| {
            settle::ring_ms(&shape(self.values[slope], Alignment::Butterworth), value(hz), self.sample_rate)
        };
        let key_ring = ring(KEY + 1, KEY) + ring(KEY + 3, KEY + 2);
        let ms = settle::reducer_ms(value(ATTACK), value(RELEASE), value(RANGE)) + rms + value(HOLD) + key_ring + auto;
        settle::frames(ms, self.sample_rate)
    }

    fn reset(&mut self) {
        aim_weights(&mut self.apply, self.routing.apply, true);
        for smoother in self.smoothers() {
            smoother.snap(smoother.target());
        }
        for c in 0..2 {
            self.manual[c].reset();
            self.dual[c].reset();
            self.hold[c] = Hold::default();
            self.rms[c].clear(self.rms_len);
        }
        self.key.reset();
        self.gain_now = [1.0; 2];
        self.gain_min = [1.0; 2];
        self.level_db = f32::NEG_INFINITY;
        self.restart_at_current();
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
        self.values.get(index).copied().unwrap_or(0.0)
    }

    fn process(&mut self, io: &mut BlockIo<'_>) {
        let key = io.key;
        let lost = matches!(key, KeyInput::Lost);
        let frames = io.left.len();
        let mut right = io.right.as_deref_mut();
        let pair = right.is_some();
        // A 2-channel instance given one channel runs as mono.
        let route = if pair { self.routing } else { routing(1, StereoMode::Linked, Focus::Both) };
        let components = route.components;
        let linked = components == 1;
        let detected = route.detected();
        let own_count = if pair { 2 } else { 1 };
        // Linked stereo keeps one rms ring per channel and reads the larger rms (not the rms of the per-sample maximum).
        let rms_per_channel = linked && pair;
        for i in 0..frames {
            if self.pos == 0 {
                self.start_segment();
            }
            let threshold = self.threshold.next();
            let slope = self.slope.next();
            let knee = self.knee.next();
            let range = self.range.next();
            let x = self.detector.next();
            let mix = self.mix.next();
            let amount = self.link.next();
            let weights = [self.apply[0].next(), self.apply[1].next()];
            let l = io.left[i];
            let r = right.as_deref().and_then(|r| r.get(i)).copied().unwrap_or(0.0);
            // Stereo dynamics step 2: the component signals through the key filter, then each source's level; in
            // Linked stereo also each channel's level for its rms ring.
            let channel_levels = key_levels(key, &mut self.key, route.split(l, r), own_count, i);
            let levels = match key {
                // Linked or mono: one source, the louder channel.
                KeyInput::Own if linked => {
                    [if pair { channel_levels[0].max(channel_levels[1]) } else { channel_levels[0] }, 0.0]
                }
                _ => channel_levels,
            };
            let mut level_db = [0.0f32; 2];
            if rms_per_channel {
                self.rms[0].push(channel_levels[0], self.rms_len);
                self.rms[1].push(channel_levels[1], self.rms_len);
            } else {
                for c in 0..components {
                    self.rms[c].push(levels[c], self.rms_len);
                }
            }
            for c in 0..components {
                if detected[c] {
                    let peak_db = gain_to_db(levels[c]);
                    level_db[c] = if x == 0.0 {
                        peak_db
                    } else {
                        let rms = if rms_per_channel { self.rms[0].level().max(self.rms[1].level()) } else { self.rms[c].level() };
                        let rms_db = gain_to_db(rms);
                        if x == 1.0 { rms_db } else { peak_db + x * (rms_db - peak_db) }
                    };
                    if !lost {
                        self.level_db = self.level_db.max(level_db[c]);
                    }
                }
            }
            let mut wanted = [0.0f32; 2];
            for c in 0..components {
                if route.apply[c] && !lost {
                    wanted[c] = reduction_db(level_db[route.source[c]], threshold, slope, knee).min(range);
                }
            }
            if route.linkable {
                let linked_db = wanted[0].max(wanted[1]);
                wanted = wanted.map(|own| link(own, linked_db, amount));
            }
            if self.pos == GAIN_SEGMENT - 1 {
                self.makeup_gain = self.end_gain;
                self.makeup_db = self.end_db;
            } else {
                self.makeup_gain += self.makeup_step;
            }
            self.pos = (self.pos + 1) % GAIN_SEGMENT;
            let mut gains = [1.0f32; 2];
            for c in 0..components {
                let held = self.hold[c].next(wanted[c], self.hold_len);
                let g = if self.auto { self.dual[c].next(held, lost) } else { self.manual[c].next(held, lost) };
                self.gain_now[c] = g;
                self.gain_min[c] = self.gain_min[c].min(g);
                let wet = if mix == 1.0 { g * self.makeup_gain } else { (1.0 - mix) + mix * g * self.makeup_gain };
                gains[c] = weighted(weights[c], wet);
            }
            route.write(&mut io.left[i], right.as_deref_mut().and_then(|r| r.get_mut(i)), l, r, gains);
        }
        self.meter_components = components as u8;
    }

    fn load_state(&mut self, state: &ParamMap) -> Result<(), DspError> {
        let values = parse_state(NAME, &PARAMS, state)?;
        for (index, value) in values.into_iter().enumerate() {
            if let Some(value) = value {
                self.store(index, value, true);
            }
        }
        aim_weights(&mut self.apply, self.routing.apply, true);
        self.restart_at_current();
        Ok(())
    }

    fn flavors(&self) -> &'static [&'static str] {
        &FLAVORS
    }

    fn param_steps(&self, index: usize) -> &'static [f32] {
        steps(index)
    }

    fn param_meta(&self, index: usize) -> ParamMeta {
        match index {
            THRESHOLD => ParamMeta::new("Threshold", Unit::Db, Scale::Linear, 1),
            RATIO => ParamMeta { labels: &RATIO_LABELS, ..ParamMeta::new("Ratio", Unit::Ratio, Scale::Log, 1) },
            KNEE => ParamMeta::new("Knee", Unit::Db, Scale::Linear, 1),
            ATTACK => ParamMeta::new("Attack", Unit::Ms, Scale::Log, 1),
            RELEASE => ParamMeta::new("Release", Unit::Ms, Scale::Log, 0),
            MAKEUP => ParamMeta::new("Makeup", Unit::Db, Scale::Linear, 1),
            RANGE => ParamMeta::new("Range", Unit::Db, Scale::Linear, 0),
            HOLD => ParamMeta::new("Hold", Unit::Ms, Scale::Linear, 0),
            DETECTOR => ParamMeta { labels: &DETECTOR_LABELS, ..ParamMeta::new("Detector", Unit::None, Scale::Linear, 0) },
            RMS_MS => ParamMeta {
                depends: Some(Depends { param: PARAMS[DETECTOR].name, values: &RMS_DETECTOR }),
                ..ParamMeta::new("RMS time", Unit::Ms, Scale::Log, 0)
            },
            RELEASE_MODE => ParamMeta { labels: &RELEASE_MODE_LABELS, ..ParamMeta::new("Release mode", Unit::None, Scale::Linear, 0) },
            MIX => ParamMeta::new("Mix", Unit::Pct, Scale::Linear, 0),
            KEY..=15 => key_param_meta(index - KEY),
            _ => stereo_param_meta(index - LINK),
        }
    }

    fn label(&self) -> &'static str {
        "Compressor"
    }

    fn category(&self) -> &'static str {
        "dynamics"
    }

    /// "Static": in + makeup - min(reduction, range), blended by mix as the audio is. Then the "Key filter" response when
    /// either key slope is on.
    fn curves(&self, sample_rate: u32, _channels: usize, points: usize) -> Vec<Curve> {
        let (freq_hz, in_db) = curve_axes(sample_rate, points);
        let (threshold, slope, knee) = (self.values[THRESHOLD], slope_of(self.values[RATIO]), self.values[KNEE]);
        let (makeup, range, mix) = (f64::from(self.values[MAKEUP]), self.values[RANGE], f64::from(self.values[MIX]) / 100.0);
        let mut curves = vec![transfer_curve("Static", &in_db, |x| {
            let reduction = f64::from(reduction_db(x as f32, threshold, slope, knee).min(range));
            x + 20.0 * ((1.0 - mix) + mix * 10f64.powf((makeup - reduction) / 20.0)).log10()
        })];
        curves.extend(self.key.curve(sample_rate, &freq_hz));
        curves
    }

    fn stereo_modes(&self) -> &'static [StereoMode] {
        &ALL_STEREO_MODES
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    /// Copies the rms rings (values, head, window and sum), the holds, both reducers of every component (manual and
    /// auto) when both instances are in the same release mode, the key filter's cascade states and the meter span
    /// (components, reducer gains, level). A source in the other release mode gives only its running reducer: self's
    /// reducer of that kind copies it and self's running one starts at its current reduction, as set_auto does. False,
    /// nothing changed, when from is not a compressor, its rings have another size, or a key filter refuses its copy.
    fn adopt_state(&mut self, from: &dyn Module) -> bool {
        let Some(from) = from.as_any().and_then(|any| any.downcast_ref::<Compressor>()) else { return false };
        if self.rms.iter().zip(&from.rms).any(|(mine, theirs)| mine.ring.len() != theirs.ring.len()) {
            return false;
        }
        // The only copy that can refuse goes first, so a refusal leaves everything as it was.
        if !self.key.copy_state_from(&from.key) {
            return false;
        }
        for c in 0..2 {
            let (mine, theirs) = (&mut self.rms[c], &from.rms[c]);
            mine.ring.copy_from_slice(&theirs.ring);
            mine.head = theirs.head;
            mine.len = theirs.len;
            mine.sum = theirs.sum;
            self.hold[c] = from.hold[c];
            if self.auto == from.auto {
                self.manual[c].copy_state_from(&from.manual[c]);
                self.dual[c].copy_state_from(&from.dual[c]);
            } else if from.auto {
                self.dual[c].copy_state_from(&from.dual[c]);
                self.manual[c].reset_to(from.dual[c].reduction_db());
            } else {
                self.manual[c].copy_state_from(&from.manual[c]);
                self.dual[c].reset_to(from.manual[c].reduction_db());
            }
        }
        self.meter_components = from.meter_components;
        self.gain_now = from.gain_now;
        self.gain_min = from.gain_min;
        self.level_db = from.level_db;
        true
    }

    fn meter(&mut self) -> ModuleMeter {
        let mut meter = ModuleMeter::NONE;
        let components = usize::from(self.meter_components);
        meter.components = self.meter_components;
        for c in 0..components {
            meter.gr_now_db[c] = clean_db(0.0 - gain_to_db(self.gain_now[c]));
            meter.gr_max_db[c] = clean_db(0.0 - gain_to_db(self.gain_min[c])).max(meter.gr_now_db[c]);
            meter.state[c] = if meter.gr_now_db[c] >= ACTIVE_DB { 2 } else { 0 };
            self.gain_min[c] = self.gain_now[c];
        }
        if components > 0 && self.level_db.is_finite() {
            meter.level = clean_db(fastmath::db_to_gain(self.level_db));
        }
        self.level_db = f32::NEG_INFINITY;
        meter
    }
}
