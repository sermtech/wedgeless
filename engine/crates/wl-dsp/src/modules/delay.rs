//! The delay module (dsp/CONTRACT.md, FX targets, reverb and delay: "delay (wet only, zero latency)"): one interp.rs
//! FracLine per side, read then write, a 12 dB/oct Butterworth loop filter, cross feed, a loop guard (clean) or a
//! saturating loop (tape), and output ducking. Wet only: the input never reaches the output directly.
//!
//! Flavors: null or "clean" reads whole samples and crossfades a changed tap over TAP_FADE_MS; "tape" glides a fractional
//! read position (one pole, rate limited, so a time change repitches) with wow, and saturates the loop.
//! Textbook techniques only (crossfaded taps, one-pole glide, rotation oscillator, the algebraic sigmoid x / sqrt(1 + x^2));
//! nothing is copied, so no third-party notice applies.
use crate::error::DspError;
use crate::fade::Crossfade;
use crate::fastmath::gain_to_db;
use crate::filters::{Alignment, Coefs, Corner, Shape, State, coefs, magnitude_db, prewarp, shape, tick};
use crate::gain_reduction::GainReduction;
use crate::interp::FracLine;
use crate::model::ParamMap;
use crate::module::{
    BlockIo, Curve, Depends, Module, ModuleMeter, ParamInfo, ParamMeta, ProcessConfig, Scale, Unit, curve_axes, nearest_step,
    parse_state, response_curve,
};
use crate::settle;
use crate::smooth::{GAIN_SEGMENT, SmoothKind, Smoother};
use std::collections::BTreeMap;
use std::f64::consts::PI;

const NAME: &str = "delay";

/// The longest effective time, ms.
pub const MAX_TIME_MS: f64 = 2000.0;
pub const TAP_FADE_MS: f32 = 50.0;
pub const TAPE_GLIDE_MS: f64 = 150.0;
/// The largest change of the tape read position per sample (playback rate 0.5..=1.5).
pub const TAPE_MAX_RATE: f64 = 0.5;
/// The smallest change of a moving tape read position per sample (lane choice, see the contract's delay section): the
/// one-pole tail ends in a straight line at this rate, so a glide comes within a sample of its target in a bounded time
/// (test D6). 0.005 is a playback rate of 0.995..=1.005, 8.6 cents.
pub const TAPE_MIN_RATE: f64 = 0.005;
pub const WOW_HZ: f64 = 0.7;
pub const WOW_MAX_MS: f64 = 1.0;
pub const DUCK_ATTACK_MS: f32 = 5.0;
pub const GUARD_RELEASE_MS: f64 = 100.0;
/// Ramp of feedback, cross, ducking and wow values.
const SMOOTH_MS: f32 = 20.0;
/// The loop filter slope, dB/oct (Butterworth, order 2).
const LOOP_SLOPE_DB: f32 = 12.0;
/// A guard gain this close to 1 is 1 (a one-pole in f64 never lands on 1 by itself).
const GUARD_SNAP: f64 = 1e-9;
/// A tape position this close to its target counts as there (adopt_state).
const GLIDE_DONE: f64 = 1e-6;
/// Reductions from this many dB count as ducking for the meter state.
const DUCK_STATE_DB: f32 = 0.001;

const TIME: usize = 0;
const NOTE: usize = 1;
const BPM: usize = 2;
const FEEDBACK: usize = 3;
const CROSS: usize = 4;
const LOOP_HP: usize = 5;
const LOOP_LP: usize = 6;
const DUCK: usize = 7;
const DUCK_THRESHOLD: usize = 8;
const DUCK_RELEASE: usize = 9;
const WOW: usize = 10;

const PARAMS: [ParamInfo; 11] = [
    ParamInfo { name: "time_ms", min: 1.0, max: 2000.0, default: 350.0 },
    ParamInfo { name: "note", min: 0.0, max: 13.0, default: 0.0 },
    ParamInfo { name: "bpm", min: 40.0, max: 240.0, default: 120.0 },
    ParamInfo { name: "feedback_pct", min: 0.0, max: 95.0, default: 35.0 },
    ParamInfo { name: "cross_pct", min: 0.0, max: 100.0, default: 0.0 },
    ParamInfo { name: "loop_hp_hz", min: 20.0, max: 2000.0, default: 100.0 },
    ParamInfo { name: "loop_lp_hz", min: 1000.0, max: 20000.0, default: 6000.0 },
    ParamInfo { name: "duck_db", min: 0.0, max: 24.0, default: 0.0 },
    ParamInfo { name: "duck_threshold_db", min: -60.0, max: 0.0, default: -30.0 },
    ParamInfo { name: "duck_release_ms", min: 20.0, max: 1000.0, default: 250.0 },
    ParamInfo { name: "wow_pct", min: 0.0, max: 100.0, default: 20.0 },
];

const NOTE_STEPS: [f32; 14] = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0];
const SYNCED: [f32; 13] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0];
/// Quarter notes per note step (0 free).
pub const NOTE_FACTORS: [f64; 14] =
    [0.0, 4.0, 2.0, 3.0, 4.0 / 3.0, 1.0, 1.5, 2.0 / 3.0, 0.5, 0.75, 1.0 / 3.0, 0.25, 0.375, 1.0 / 6.0];
const NOTE_LABELS: [(f32, &str); 14] = [
    (0.0, "Free"),
    (1.0, "1/1"),
    (2.0, "1/2"),
    (3.0, "1/2 dotted"),
    (4.0, "1/2 triplet"),
    (5.0, "1/4"),
    (6.0, "1/4 dotted"),
    (7.0, "1/4 triplet"),
    (8.0, "1/8"),
    (9.0, "1/8 dotted"),
    (10.0, "1/8 triplet"),
    (11.0, "1/16"),
    (12.0, "1/16 dotted"),
    (13.0, "1/16 triplet"),
];
const CROSS_LABELS: [(f32, &str); 1] = [(100.0, "Ping-pong")];
const DUCK_LABELS: [(f32, &str); 1] = [(0.0, "Off")];

/// The flavor a spec names: null or "clean", or "tape".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    Clean,
    Tape,
}

/// The effective time t in ms: time_ms when note is 0, else min(2000, 60000 / bpm x factor).
pub fn effective_ms(time_ms: f32, note: f32, bpm: f32) -> f64 {
    let step = note as usize;
    if step == 0 || step >= NOTE_FACTORS.len() {
        return f64::from(time_ms);
    }
    (60000.0 / f64::from(bpm) * NOTE_FACTORS[step]).min(MAX_TIME_MS)
}

/// D* = max(1, round(t x fs / 1000)) samples.
pub fn target_frames(time_ms: f64, sample_rate: u32) -> usize {
    ((time_ms * f64::from(sample_rate) / 1000.0).round() as usize).max(1)
}

/// The per-sample coefficient of a one-pole with this time constant: 1 - exp(-1 / samples); 1 below one sample.
fn one_pole(ms: f64, sample_rate: u32) -> f64 {
    let samples = ms * f64::from(sample_rate) / 1000.0;
    if samples < 1.0 { 1.0 } else { 1.0 - (-1.0 / samples).exp() }
}

pub struct Delay {
    flavor: Flavor,
    sample_rate: u32,
    channels: usize,
    /// The time params (no ramp: a change of D* fades or glides).
    time_ms: f32,
    note: f32,
    bpm: f32,
    /// D*, samples.
    target: usize,
    feedback: Smoother,
    cross: Smoother,
    duck_db: Smoother,
    duck_threshold: Smoother,
    duck_release_ms: f32,
    wow: Smoother,
    hp: Corner,
    lp: Corner,
    loop_shape: Shape,
    hp_coefs: Coefs,
    lp_coefs: Coefs,
    hp_state: [State; 2],
    lp_state: [State; 2],
    lines: [FracLine; 2],
    /// Clean: the tap read now, the tap a running fade leaves, and the fade.
    tap: usize,
    old_tap: usize,
    fade: Crossfade,
    fade_frames: u32,
    /// Tape: the read position D(n) and the glide coefficient.
    pos: f64,
    glide_coef: f64,
    /// Wow: depth in samples at wow 100 %, the rotation (sin, cos) and its step, samples since the last renormalisation.
    wow_samples: f64,
    wow_sin: f64,
    wow_cos: f64,
    wow_step: (f64, f64),
    wow_count: usize,
    /// Clean loop guard gain and its release coefficient.
    guard: f64,
    guard_coef: f64,
    reducer: GainReduction,
    duck_gain: f32,
    /// Meter span: the lowest ducking gain, the detector peak, guard episodes; processed since prepare.
    gain_min: f32,
    level: f32,
    events: u32,
    processed: bool,
}

impl Delay {
    /// The clean flavor.
    pub fn new() -> Self {
        Self::with_flavor(Flavor::Clean)
    }

    /// The tape flavor.
    pub fn tape() -> Self {
        Self::with_flavor(Flavor::Tape)
    }

    pub fn with_flavor(flavor: Flavor) -> Self {
        let linear = |index: usize| Smoother::new(SmoothKind::Linear, PARAMS[index].default);
        let loop_shape = shape(LOOP_SLOPE_DB, Alignment::Butterworth);
        let mut hp = Corner::new(PARAMS[LOOP_HP].default);
        let mut lp = Corner::new(PARAMS[LOOP_LP].default);
        hp.set_order(loop_shape.order());
        lp.set_order(loop_shape.order());
        let hp_coefs = coefs(&loop_shape, hp.next().0);
        let lp_coefs = coefs(&loop_shape, lp.next().0);
        let mut delay = Self {
            flavor,
            sample_rate: 48_000,
            channels: 2,
            time_ms: PARAMS[TIME].default,
            note: PARAMS[NOTE].default,
            bpm: PARAMS[BPM].default,
            target: 1,
            feedback: linear(FEEDBACK),
            cross: linear(CROSS),
            duck_db: linear(DUCK),
            duck_threshold: linear(DUCK_THRESHOLD),
            duck_release_ms: PARAMS[DUCK_RELEASE].default,
            wow: linear(WOW),
            hp,
            lp,
            loop_shape,
            hp_coefs,
            lp_coefs,
            hp_state: [State::default(); 2],
            lp_state: [State::default(); 2],
            lines: [FracLine::new(4), FracLine::new(4)],
            tap: 1,
            old_tap: 1,
            fade: Crossfade::new(0),
            fade_frames: 0,
            pos: 1.0,
            glide_coef: 1.0,
            wow_samples: 0.0,
            wow_sin: 0.0,
            wow_cos: 1.0,
            wow_step: (1.0, 0.0),
            wow_count: 0,
            guard: 1.0,
            guard_coef: 1.0,
            reducer: GainReduction::new(),
            duck_gain: 1.0,
            gain_min: 1.0,
            level: 0.0,
            events: 0,
            processed: false,
        };
        delay.reducer.set_times(DUCK_ATTACK_MS, delay.duck_release_ms);
        delay.target = target_frames(delay.effective_ms(), delay.sample_rate);
        delay.settle_time();
        delay
    }

    pub fn flavor(&self) -> Flavor {
        self.flavor
    }

    /// Control thread, before prepare: the spec's flavor (None is clean). An unknown name is refused and changes nothing.
    pub fn set_flavor(&mut self, flavor: Option<&str>) -> Result<(), DspError> {
        self.flavor = match flavor {
            None | Some("clean") => Flavor::Clean,
            Some("tape") => Flavor::Tape,
            Some(other) => {
                return Err(DspError::BadValue { what: format!("{NAME}.flavor"), value: format!("{:?}", Some(other)) });
            }
        };
        Ok(())
    }

    /// The effective time t of the target params, ms.
    pub fn effective_ms(&self) -> f64 {
        effective_ms(self.time_ms, self.note, self.bpm)
    }

    /// The read position at its target at once: no fade, no glide.
    fn settle_time(&mut self) {
        self.tap = self.target;
        self.old_tap = self.target;
        self.fade = Crossfade::new(self.fade_frames);
        self.pos = self.target as f64;
    }

    /// A time change leaves no transition running: clean fades or tape glides.
    fn in_transition(&self) -> bool {
        match self.flavor {
            Flavor::Clean => self.fade.is_active(),
            Flavor::Tape => (self.pos - self.target as f64).abs() > GLIDE_DONE,
        }
    }

    /// A stored value: clamped, the note on its step; smoothers and corners move (or snap when snap).
    fn apply(&mut self, index: usize, value: f32, snap: bool) {
        let Some(info) = PARAMS.get(index) else { return };
        if !value.is_finite() {
            return;
        }
        let mut value = value.clamp(info.min, info.max);
        if index == NOTE {
            value = nearest_step(&NOTE_STEPS, value);
        }
        let set = |s: &mut Smoother, v: f32| if snap { s.snap(v) } else { s.set_target(v) };
        match index {
            TIME | NOTE | BPM => {
                match index {
                    TIME => self.time_ms = value,
                    NOTE => self.note = value,
                    _ => self.bpm = value,
                }
                self.target = target_frames(self.effective_ms(), self.sample_rate);
                if snap {
                    self.settle_time();
                }
            }
            FEEDBACK => set(&mut self.feedback, value),
            CROSS => set(&mut self.cross, value),
            LOOP_HP | LOOP_LP => {
                let corner = if index == LOOP_HP { &mut self.hp } else { &mut self.lp };
                if snap { corner.snap(value) } else { corner.set_hz(value) }
            }
            DUCK => set(&mut self.duck_db, value),
            DUCK_THRESHOLD => set(&mut self.duck_threshold, value),
            DUCK_RELEASE => {
                if value != self.duck_release_ms {
                    self.duck_release_ms = value;
                    self.reducer.set_times(DUCK_ATTACK_MS, value);
                }
            }
            _ => set(&mut self.wow, value),
        }
    }

    /// Clean: the tap of this sample, crossfading a changed D* (a change during a fade waits for its end).
    #[inline]
    fn read_clean(&mut self, channels: usize) -> [f32; 2] {
        if !self.fade.is_active() && self.tap != self.target {
            self.old_tap = self.tap;
            self.tap = self.target;
            self.fade.start();
        }
        let mut r = [0.0f32; 2];
        if self.fade.is_active() {
            let (from, to) = self.fade.next();
            for (c, line) in self.lines.iter().enumerate().take(channels) {
                r[c] = from * line.read_int(self.old_tap) + to * line.read_int(self.tap);
            }
        } else {
            for (c, line) in self.lines.iter().enumerate().take(channels) {
                r[c] = line.read_int(self.tap);
            }
        }
        r
    }

    /// Tape: D(n) one step toward D* (one pole, at most TAPE_MAX_RATE and at least TAPE_MIN_RATE per sample, landing
    /// exactly), plus wow, read with Catmull-Rom.
    #[inline]
    fn read_tape(&mut self, channels: usize, wow: f32) -> [f32; 2] {
        let error = self.target as f64 - self.pos;
        if error != 0.0 {
            let step = (error * self.glide_coef).clamp(-TAPE_MAX_RATE, TAPE_MAX_RATE);
            let step = if step.abs() < TAPE_MIN_RATE { TAPE_MIN_RATE.copysign(error) } else { step };
            self.pos = if step.abs() >= error.abs() { self.target as f64 } else { self.pos + step };
        }
        let read = self.pos + f64::from(wow) * self.wow_samples * self.wow_sin;
        // The rotation oscillator: sin(2 pi WOW_HZ n / fs), renormalised once per GAIN_SEGMENT (no libm).
        let (cos_step, sin_step) = self.wow_step;
        let (s, c) = (self.wow_sin * cos_step + self.wow_cos * sin_step, self.wow_cos * cos_step - self.wow_sin * sin_step);
        self.wow_count += 1;
        if self.wow_count >= GAIN_SEGMENT {
            self.wow_count = 0;
            let k = 1.5 - 0.5 * (s * s + c * c);
            self.wow_sin = s * k;
            self.wow_cos = c * k;
        } else {
            self.wow_sin = s;
            self.wow_cos = c;
        }
        let mut r = [0.0f32; 2];
        for (c, line) in self.lines.iter().enumerate().take(channels) {
            r[c] = line.read_cubic(read);
        }
        r
    }

    /// One sample of every channel in place.
    #[inline]
    fn tick(&mut self, x: [f32; 2], channels: usize) -> [f32; 2] {
        let fb = f64::from(self.feedback.next()) / 100.0;
        let cross = f64::from(self.cross.next()) / 100.0;
        let duck = self.duck_db.next();
        let threshold = self.duck_threshold.next();
        let wow = self.wow.next() / 100.0;
        let (g, moved) = self.hp.next();
        if moved {
            self.hp_coefs = coefs(&self.loop_shape, g);
        }
        let (g, moved) = self.lp.next();
        if moved {
            self.lp_coefs = coefs(&self.loop_shape, g);
        }
        // 1. Read.
        let r = match self.flavor {
            Flavor::Clean => self.read_clean(channels),
            Flavor::Tape => self.read_tape(channels, wow),
        };
        // 2. Loop filter.
        let mut f = [0.0f64; 2];
        for c in 0..channels {
            let high = tick(&self.loop_shape, &self.hp_coefs, &mut self.hp_state[c], f64::from(r[c]), true);
            f[c] = tick(&self.loop_shape, &self.lp_coefs, &mut self.lp_state[c], high, false);
        }
        // 3. Cross.
        if channels == 2 {
            f = [(1.0 - cross) * f[0] + cross * f[1], (1.0 - cross) * f[1] + cross * f[0]];
        }
        // 4. Feedback.
        let mut w = [0.0f64; 2];
        for c in 0..channels {
            w[c] = f64::from(x[c]) + fb * f[c];
        }
        // 5. Guard or saturation, 6. write.
        match self.flavor {
            Flavor::Clean => {
                let peak = w[0].abs().max(if channels == 2 { w[1].abs() } else { 0.0 });
                let mut released = self.guard + (1.0 - self.guard) * self.guard_coef;
                if 1.0 - released < GUARD_SNAP {
                    released = 1.0;
                }
                // f64::min ignores a NaN bound, so a non-finite peak leaves the guard finite.
                let gain = released.min(1.0 / peak);
                if self.guard == 1.0 && gain < 1.0 {
                    self.events = self.events.saturating_add(1);
                }
                self.guard = gain;
                for c in 0..channels {
                    self.lines[c].write((w[c] * gain).clamp(-1.0, 1.0) as f32);
                }
            }
            Flavor::Tape => {
                for c in 0..channels {
                    self.lines[c].write((w[c] / (1.0 + w[c] * w[c]).sqrt()) as f32);
                }
            }
        }
        // Ducking, on the input level; skipped while settled at 0 dB.
        let level = x[0].abs().max(if channels == 2 { x[1].abs() } else { 0.0 });
        if level.is_finite() && level > self.level {
            self.level = level;
        }
        if !(self.duck_gain == 1.0 && duck == 0.0 && self.duck_db.is_settled()) {
            let wanted = duck * ((gain_to_db(level) - threshold + 3.0) / 6.0).clamp(0.0, 1.0);
            self.duck_gain = self.reducer.next(wanted, false);
            self.gain_min = self.gain_min.min(self.duck_gain);
        }
        [r[0] * self.duck_gain, r[1] * self.duck_gain]
    }
}

impl Default for Delay {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for Delay {
    fn prepare(&mut self, config: &ProcessConfig) -> Result<(), DspError> {
        config.check(NAME)?;
        let fs = config.sample_rate;
        self.sample_rate = fs;
        self.channels = config.channels;
        let capacity = ((MAX_TIME_MS + WOW_MAX_MS) * f64::from(fs) / 1000.0).ceil() as usize + 8;
        self.lines = [FracLine::new(capacity), FracLine::new(if config.channels == 2 { capacity } else { 4 })];
        self.fade_frames = (f64::from(TAP_FADE_MS) * f64::from(fs) / 1000.0).round() as u32;
        self.glide_coef = one_pole(TAPE_GLIDE_MS, fs);
        self.guard_coef = one_pole(GUARD_RELEASE_MS, fs);
        self.wow_samples = WOW_MAX_MS * f64::from(fs) / 1000.0;
        let angle = 2.0 * PI * WOW_HZ / f64::from(fs);
        self.wow_step = (angle.cos(), angle.sin());
        for s in [&mut self.feedback, &mut self.cross, &mut self.duck_db, &mut self.duck_threshold, &mut self.wow] {
            s.prepare(fs, SMOOTH_MS);
        }
        self.hp.prepare(fs);
        self.lp.prepare(fs);
        self.reducer.prepare(fs);
        self.reducer.set_times(DUCK_ATTACK_MS, self.duck_release_ms);
        self.target = target_frames(self.effective_ms(), fs);
        self.reset();
        self.processed = false;
        Ok(())
    }

    fn latency_samples(&self) -> u32 {
        0
    }

    /// Settle table: repeats_ms(t, feedback) + the loop filter rings + the ducking reducer when duck_db > 0.
    fn settle_samples(&self) -> u32 {
        let ms = settle::repeats_ms(self.effective_ms(), f64::from(self.feedback.target()) / 100.0)
            + settle::ring_ms(&self.loop_shape, f64::from(self.hp.hz_target()), self.sample_rate)
            + settle::ring_ms(&self.loop_shape, f64::from(self.lp.hz_target()), self.sample_rate)
            + if self.duck_db.target() > 0.0 {
                settle::reducer_ms(f64::from(DUCK_ATTACK_MS), f64::from(self.duck_release_ms), f64::from(self.duck_db.target()))
            } else {
                0.0
            };
        settle::frames(ms, self.sample_rate)
    }

    fn reset(&mut self) {
        for line in &mut self.lines {
            line.reset();
        }
        self.hp_state = [State::default(); 2];
        self.lp_state = [State::default(); 2];
        let (hp, lp) = (self.hp.hz_target(), self.lp.hz_target());
        self.hp.snap(hp);
        self.lp.snap(lp);
        self.hp_coefs = coefs(&self.loop_shape, self.hp.next().0);
        self.lp_coefs = coefs(&self.loop_shape, self.lp.next().0);
        for s in [&mut self.feedback, &mut self.cross, &mut self.duck_db, &mut self.duck_threshold, &mut self.wow] {
            let target = s.target();
            s.snap(target);
        }
        self.settle_time();
        self.wow_sin = 0.0;
        self.wow_cos = 1.0;
        self.wow_count = 0;
        self.guard = 1.0;
        self.reducer.reset();
        self.duck_gain = 1.0;
        self.gain_min = 1.0;
        self.level = 0.0;
        self.events = 0;
    }

    fn params(&self) -> &'static [ParamInfo] {
        &PARAMS
    }

    fn set_param(&mut self, index: usize, value: f32) {
        self.apply(index, value, false);
    }

    fn param(&self, index: usize) -> f32 {
        match index {
            TIME => self.time_ms,
            NOTE => self.note,
            BPM => self.bpm,
            FEEDBACK => self.feedback.target(),
            CROSS => self.cross.target(),
            LOOP_HP => self.hp.hz_target(),
            LOOP_LP => self.lp.hz_target(),
            DUCK => self.duck_db.target(),
            DUCK_THRESHOLD => self.duck_threshold.target(),
            DUCK_RELEASE => self.duck_release_ms,
            WOW => self.wow.target(),
            _ => 0.0,
        }
    }

    fn param_steps(&self, index: usize) -> &'static [f32] {
        if index == NOTE { &NOTE_STEPS } else { &[] }
    }

    fn process(&mut self, io: &mut BlockIo<'_>) {
        self.processed = true;
        let channels = if io.right.is_some() && self.channels == 2 { 2 } else { 1 };
        let frames = io.left.len();
        let mut right = io.right.as_deref_mut();
        for i in 0..frames {
            let xr = right.as_deref().and_then(|r| r.get(i).copied()).unwrap_or(0.0);
            let y = self.tick([io.left[i], xr], channels);
            io.left[i] = y[0];
            if channels == 2 {
                if let Some(sample) = right.as_deref_mut().and_then(|r| r.get_mut(i)) {
                    *sample = y[1];
                }
            }
        }
    }

    fn meter(&mut self) -> ModuleMeter {
        if !self.processed {
            return ModuleMeter::NONE;
        }
        let now = 0.0 - gain_to_db(self.duck_gain);
        let max = (0.0 - gain_to_db(self.gain_min)).max(now);
        let meter = ModuleMeter {
            components: 1,
            gr_max_db: [max, 0.0],
            gr_now_db: [now, 0.0],
            level: self.level,
            state: [if now >= DUCK_STATE_DB { 2 } else { 0 }, 0],
            events: if self.flavor == Flavor::Clean { self.events } else { 0 },
        };
        self.gain_min = self.duck_gain;
        self.level = 0.0;
        self.events = 0;
        meter
    }

    fn flavors(&self) -> &'static [&'static str] {
        &["clean", "tape"]
    }

    fn wet_only(&self) -> bool {
        true
    }

    /// duck_db above 0 runs the ducking detector and reducer every sample (DSP-IPC 9.1 rule 3d).
    fn param_work_floor(&self, index: usize) -> Option<f32> {
        (index == DUCK).then_some(0.0)
    }

    fn set_flavor(&mut self, flavor: Option<&str>) -> Result<(), DspError> {
        Delay::set_flavor(self, flavor)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    /// Copies both lines with their positions, the loop filter states, the guard gain, the ducking reducer, the wow
    /// oscillator and the read position. False, nothing changed, when the flavor, rate or line sizes differ, either runs
    /// a tap fade or a tape glide, from's read position is not self's D*, or a loop corner of from still moves.
    fn adopt_state(&mut self, from: &dyn Module) -> bool {
        let Some(from) = from.as_any().and_then(|any| any.downcast_ref::<Delay>()) else { return false };
        let same_lines = self.lines.iter().zip(&from.lines).all(|(a, b)| a.capacity() == b.capacity());
        if from.flavor != self.flavor || from.sample_rate != self.sample_rate || from.channels != self.channels || !same_lines {
            return false;
        }
        if self.in_transition() || from.in_transition() || !from.hp.is_settled() || !from.lp.is_settled() {
            return false;
        }
        let at_target = match self.flavor {
            Flavor::Clean => from.tap == self.target,
            Flavor::Tape => (from.pos - self.target as f64).abs() <= GLIDE_DONE,
        };
        if !at_target {
            return false;
        }
        for (mine, theirs) in self.lines.iter_mut().zip(&from.lines) {
            mine.copy_from(theirs);
        }
        self.hp_state = from.hp_state;
        self.lp_state = from.lp_state;
        self.tap = from.tap;
        self.old_tap = from.tap;
        self.pos = from.pos;
        self.wow_sin = from.wow_sin;
        self.wow_cos = from.wow_cos;
        self.wow_count = from.wow_count;
        self.guard = from.guard;
        self.reducer.copy_state_from(&from.reducer);
        self.duck_gain = from.duck_gain;
        true
    }

    fn param_meta(&self, index: usize) -> ParamMeta {
        let grouped = |group: &'static str, meta: ParamMeta| ParamMeta { group, ..meta };
        match index {
            TIME => ParamMeta {
                depends: Some(Depends { param: "note", values: &NOTE_STEPS[..1] }),
                ..ParamMeta::new("Time", Unit::Ms, Scale::Log, 0)
            },
            NOTE => ParamMeta { labels: &NOTE_LABELS, ..ParamMeta::new("Sync", Unit::None, Scale::Linear, 0) },
            BPM => ParamMeta {
                depends: Some(Depends { param: "note", values: &SYNCED }),
                ..ParamMeta::new("Tempo", Unit::Bpm, Scale::Linear, 1)
            },
            FEEDBACK => ParamMeta::new("Feedback", Unit::Pct, Scale::Linear, 0),
            CROSS => ParamMeta { labels: &CROSS_LABELS, ..ParamMeta::new("Cross", Unit::Pct, Scale::Linear, 0) },
            LOOP_HP => grouped("Loop", ParamMeta::new("Loop low cut", Unit::Hz, Scale::Log, 0)),
            LOOP_LP => grouped("Loop", ParamMeta::new("Loop high cut", Unit::Hz, Scale::Log, 0)),
            DUCK => grouped("Ducking", ParamMeta { labels: &DUCK_LABELS, ..ParamMeta::new("Duck", Unit::Db, Scale::Linear, 1) }),
            DUCK_THRESHOLD => grouped("Ducking", ParamMeta::new("Duck threshold", Unit::Db, Scale::Linear, 1)),
            DUCK_RELEASE => grouped("Ducking", ParamMeta::new("Duck release", Unit::Ms, Scale::Log, 0)),
            _ => grouped("Tape", ParamMeta::new("Wow", Unit::Pct, Scale::Linear, 0)),
        }
    }

    fn label(&self) -> &'static str {
        "Delay"
    }

    fn category(&self) -> &'static str {
        "delay"
    }

    /// "Loop filter": one pass of the loop high-pass and low-pass at their targets; "Time": the effective time t.
    fn curves(&self, sample_rate: u32, _channels: usize, points: usize) -> Vec<Curve> {
        let (freq_hz, _) = curve_axes(sample_rate, points);
        let g_hp = prewarp(f64::from(self.hp.hz_target()), sample_rate);
        let g_lp = prewarp(f64::from(self.lp.hz_target()), sample_rate);
        let shape = &self.loop_shape;
        let loop_filter = response_curve("Loop filter", &freq_hz, |f| {
            magnitude_db(shape, g_hp, f, sample_rate, true) + magnitude_db(shape, g_lp, f, sample_rate, false)
        });
        let values = BTreeMap::from([("time_ms".to_string(), self.effective_ms())]);
        vec![loop_filter, Curve::Marks { label: "Time".to_string(), values }]
    }

    fn load_state(&mut self, state: &ParamMap) -> Result<(), DspError> {
        let values = parse_state(NAME, &PARAMS, state)?;
        for (index, value) in values.iter().enumerate() {
            if let Some(value) = *value {
                self.apply(index, value, true);
            }
        }
        self.reset();
        Ok(())
    }
}
