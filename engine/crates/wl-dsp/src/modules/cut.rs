//! The cut module: a low-cut and a high-cut, Butterworth or Linkwitz-Riley, slopes to 96 dB/oct, no latency
//! (dsp/CONTRACT.md, Built-in modules, cut). Each side is a filters.rs cascade of TPT sections in f64 driven by a Corner
//! (prewarped, g moving every sample), so a Butterworth corner is exactly -3.01 dB and a Linkwitz-Riley one -6.02 dB.
//! A slope or type change warm-starts the new cascade unheard on the live input (filters::warm_frames: WARM_MS or longer for
//! low corners and steep slopes), then crossfades to it.
use crate::error::DspError;
use crate::fade::Crossfade;
use crate::filters::{Alignment, Coefs, Corner, Shape, State, coefs, magnitude_db, prewarp, shape, tick};
use crate::model::ParamMap;
use crate::module::{
    BlockIo, Curve, Module, ParamInfo, ParamMeta, ProcessConfig, Scale, Unit, curve_axes, nearest_step, parse_state, response_curve,
};
use crate::settle;

const NAME: &str = "cut";
const SLOPE_FADE_MS: f32 = 10.0;
const PARAMS: [ParamInfo; 6] = [
    ParamInfo { name: "hp_hz", min: 10.0, max: 2000.0, default: 80.0 },
    ParamInfo { name: "hp_slope", min: 0.0, max: 96.0, default: 0.0 },
    ParamInfo { name: "lp_hz", min: 1000.0, max: 22000.0, default: 18000.0 },
    ParamInfo { name: "lp_slope", min: 0.0, max: 96.0, default: 0.0 },
    ParamInfo { name: "hp_type", min: 0.0, max: 1.0, default: 0.0 },
    ParamInfo { name: "lp_type", min: 0.0, max: 1.0, default: 0.0 },
];
const SLOPE_STEPS: [f32; 9] = [0.0, 6.0, 12.0, 18.0, 24.0, 36.0, 48.0, 72.0, 96.0];
/// 0 Butterworth, 1 Linkwitz-Riley.
const TYPE_STEPS: [f32; 2] = [0.0, 1.0];
/// One per SLOPE_STEPS entry, in order (the Butterworth slope; Linkwitz-Riley runs the cut's own order rule).
const SLOPE_LABELS: [(f32, &str); 9] = [
    (0.0, "Off"),
    (6.0, "6 dB/oct"),
    (12.0, "12 dB/oct"),
    (18.0, "18 dB/oct"),
    (24.0, "24 dB/oct"),
    (36.0, "36 dB/oct"),
    (48.0, "48 dB/oct"),
    (72.0, "72 dB/oct"),
    (96.0, "96 dB/oct"),
];
const TYPE_LABELS: [(f32, &str); 2] = [(0.0, "Butterworth"), (1.0, "Linkwitz-Riley")];

/// What a param index sets: a side's corner, slope or type.
enum Param {
    Hz,
    Slope,
    Type,
}

/// The side (true = high-pass) and the kind of a param index.
fn param_of(index: usize) -> Option<(bool, Param)> {
    match index {
        0 => Some((true, Param::Hz)),
        1 => Some((true, Param::Slope)),
        2 => Some((false, Param::Hz)),
        3 => Some((false, Param::Slope)),
        4 => Some((true, Param::Type)),
        5 => Some((false, Param::Type)),
        _ => None,
    }
}

/// The value a param stores: clamped, a slope or type on its nearest step (tie up).
fn stored(index: usize, value: f32) -> f32 {
    let info = &PARAMS[index];
    nearest_step(steps_of(index), value.clamp(info.min, info.max))
}

fn steps_of(index: usize) -> &'static [f32] {
    match param_of(index) {
        Some((_, Param::Slope)) => &SLOPE_STEPS,
        Some((_, Param::Type)) => &TYPE_STEPS,
        _ => &[],
    }
}

fn frames(ms: f32, sample_rate: u32) -> u32 {
    (f64::from(ms) * f64::from(sample_rate) / 1000.0).round() as u32
}

/// Where a slope or type change is: none, the new cascade warming up (frames left), or the crossfade to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Idle,
    Warm(u32),
    Fade,
}

/// One side of the module (the high-pass or the low-pass) on both channels.
struct Side {
    high: bool,
    corner: Corner,
    /// The slope and type params (steps) and the shape they ask for.
    slope: f32,
    kind: f32,
    wanted: Shape,
    /// The running cascade: shape, coefficients and memory per channel.
    shape: Shape,
    coefs: Coefs,
    state: [State; 2],
    /// While a change runs: the cascade being replaced.
    old_shape: Shape,
    old_coefs: Coefs,
    old_state: [State; 2],
    change: Change,
    fade: Crossfade,
}

impl Side {
    fn new(high: bool, hz: f32) -> Self {
        let mut corner = Corner::new(hz);
        let coefs = coefs(&Shape::EMPTY, corner.next().0);
        Self {
            high,
            corner,
            slope: 0.0,
            kind: 0.0,
            wanted: Shape::EMPTY,
            shape: Shape::EMPTY,
            coefs,
            state: [State::default(); 2],
            old_shape: Shape::EMPTY,
            old_coefs: coefs,
            old_state: [State::default(); 2],
            change: Change::Idle,
            fade: Crossfade::new(0),
        }
    }

    /// libm (sin) when the slope or type changes; nothing otherwise.
    fn set_shape(&mut self, slope: f32, kind: f32) {
        if slope == self.slope && kind == self.kind {
            return;
        }
        self.slope = slope;
        self.kind = kind;
        let alignment = if kind >= 1.0 { Alignment::LinkwitzRiley } else { Alignment::Butterworth };
        self.wanted = shape(slope, alignment);
        self.sync_order();
    }

    /// The corner's rate follows the largest order of the running, the wanted and (while a change runs) the old cascade.
    fn sync_order(&mut self) {
        let mut order = self.shape.order().max(self.wanted.order());
        if self.change != Change::Idle {
            order = order.max(self.old_shape.order());
        }
        self.corner.set_order(order);
    }

    /// Clears the memory, settles the corner and takes the wanted shape at once; any change in progress ends.
    fn reset(&mut self) {
        let target = self.corner.hz_target();
        self.corner.snap(target);
        let g = self.corner.next().0;
        self.shape = self.wanted;
        self.coefs = coefs(&self.shape, g);
        self.state = [State::default(); 2];
        self.old_state = [State::default(); 2];
        self.change = Change::Idle;
        self.fade = Crossfade::new(0);
        self.sync_order();
    }

    /// Control thread. The ring of the wanted shape at the target corner (dsp/CONTRACT.md, Settle).
    fn settle_ms(&self, sample_rate: u32) -> f64 {
        settle::ring_ms(&self.wanted, f64::from(self.corner.hz_target()), sample_rate)
    }

    /// No change running or waiting: the running shape is the wanted one.
    fn is_steady(&self) -> bool {
        self.change == Change::Idle && self.wanted == self.shape
    }

    fn is_off(&self) -> bool {
        self.shape.is_empty() && self.change == Change::Idle
    }

    /// Once per sample, before the channels: move the corner, start a wanted change when none runs, step the warm-up or
    /// fade. Returns the crossfade gains (old, new) for this sample; (1, 0) while the new cascade warms up.
    fn begin_sample(&mut self, fade_frames: u32) -> (f32, f32) {
        let (g, moved) = self.corner.next();
        if self.change == Change::Idle && self.wanted != self.shape {
            self.old_shape = self.shape;
            self.old_state = self.state;
            self.shape = self.wanted;
            self.state = [State::default(); 2];
            self.change = Change::Warm(self.corner.warm_frames(&self.shape));
            self.old_coefs = coefs(&self.old_shape, g);
            self.coefs = coefs(&self.shape, g);
        } else if moved {
            self.coefs = coefs(&self.shape, g);
            if self.change != Change::Idle {
                self.old_coefs = coefs(&self.old_shape, g);
            }
        }
        match self.change {
            Change::Idle => (0.0, 1.0),
            Change::Warm(left) => {
                if left <= 1 {
                    self.change = Change::Fade;
                    self.fade = Crossfade::new(fade_frames);
                    self.fade.start();
                } else {
                    self.change = Change::Warm(left - 1);
                }
                (1.0, 0.0)
            }
            Change::Fade => {
                let gains = self.fade.next();
                if !self.fade.is_active() {
                    self.change = Change::Idle;
                    self.old_state = [State::default(); 2];
                    self.sync_order();
                }
                gains
            }
        }
    }

    /// One channel's sample; both cascades run while a change does.
    fn process(&mut self, channel: usize, x: f64, gains: (f32, f32)) -> f64 {
        let new = tick(&self.shape, &self.coefs, &mut self.state[channel], x, self.high);
        if self.change == Change::Idle {
            return new;
        }
        let old = tick(&self.old_shape, &self.old_coefs, &mut self.old_state[channel], x, self.high);
        f64::from(gains.0) * old + f64::from(gains.1) * new
    }
}

pub struct Cut {
    sample_rate: u32,
    fade_frames: u32,
    hp: Side,
    lp: Side,
}

impl Cut {
    pub fn new() -> Self {
        Self {
            sample_rate: 48_000,
            fade_frames: frames(SLOPE_FADE_MS, 48_000),
            hp: Side::new(true, PARAMS[0].default),
            lp: Side::new(false, PARAMS[2].default),
        }
    }

    fn side(&mut self, high: bool) -> &mut Side {
        if high { &mut self.hp } else { &mut self.lp }
    }

    /// A stored value: a corner moves over its ramp (or snaps when `snap`), a slope or type asks for a new shape.
    fn apply(&mut self, index: usize, value: f32, snap: bool) {
        let Some((high, param)) = param_of(index) else { return };
        let value = stored(index, value);
        let side = self.side(high);
        match param {
            Param::Hz if snap => side.corner.snap(value),
            Param::Hz => side.corner.set_hz(value),
            Param::Slope => side.set_shape(value, side.kind),
            Param::Type => side.set_shape(side.slope, value),
        }
    }
}

impl Default for Cut {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for Cut {
    fn prepare(&mut self, config: &ProcessConfig) -> Result<(), DspError> {
        config.check(NAME)?;
        self.sample_rate = config.sample_rate;
        self.fade_frames = frames(SLOPE_FADE_MS, config.sample_rate);
        self.hp.corner.prepare(config.sample_rate);
        self.lp.corner.prepare(config.sample_rate);
        self.reset();
        Ok(())
    }

    fn latency_samples(&self) -> u32 {
        0
    }

    /// Settle table: the rings of both sides at their targets, summed in ms.
    fn settle_samples(&self) -> u32 {
        settle::frames(self.hp.settle_ms(self.sample_rate) + self.lp.settle_ms(self.sample_rate), self.sample_rate)
    }

    fn reset(&mut self) {
        self.hp.reset();
        self.lp.reset();
    }

    fn params(&self) -> &'static [ParamInfo] {
        &PARAMS
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if value.is_finite() {
            self.apply(index, value, false);
        }
    }

    fn param(&self, index: usize) -> f32 {
        match index {
            0 => self.hp.corner.hz_target(),
            1 => self.hp.slope,
            2 => self.lp.corner.hz_target(),
            3 => self.lp.slope,
            4 => self.hp.kind,
            5 => self.lp.kind,
            _ => 0.0,
        }
    }

    fn param_steps(&self, index: usize) -> &'static [f32] {
        steps_of(index)
    }

    fn param_meta(&self, index: usize) -> ParamMeta {
        match index {
            0 => ParamMeta::new("Low cut", Unit::Hz, Scale::Log, 0),
            1 => ParamMeta { labels: &SLOPE_LABELS, ..ParamMeta::new("Low slope", Unit::DbPerOct, Scale::Linear, 0) },
            2 => ParamMeta::new("High cut", Unit::Hz, Scale::Log, 0),
            3 => ParamMeta { labels: &SLOPE_LABELS, ..ParamMeta::new("High slope", Unit::DbPerOct, Scale::Linear, 0) },
            4 => ParamMeta { labels: &TYPE_LABELS, ..ParamMeta::new("Low shape", Unit::None, Scale::Linear, 0) },
            _ => ParamMeta { labels: &TYPE_LABELS, ..ParamMeta::new("High shape", Unit::None, Scale::Linear, 0) },
        }
    }

    fn label(&self) -> &'static str {
        "Low/High Cut"
    }

    fn category(&self) -> &'static str {
        "filter"
    }

    /// "Cut": both sides at their target corners, slopes and types; a slope of 0 is flat.
    fn curves(&self, sample_rate: u32, _channels: usize, points: usize) -> Vec<Curve> {
        let (freq_hz, _) = curve_axes(sample_rate, points);
        let side = |hz: usize, slope: usize, kind: usize, high: bool| {
            let alignment = if self.param(kind) >= 1.0 { Alignment::LinkwitzRiley } else { Alignment::Butterworth };
            let shape = shape(self.param(slope), alignment);
            let g = prewarp(f64::from(self.param(hz)), sample_rate);
            move |f: f64| if shape.is_empty() { 0.0 } else { magnitude_db(&shape, g, f, sample_rate, high) }
        };
        let (hp, lp) = (side(0, 1, 4, true), side(2, 3, 5, false));
        vec![response_curve("Cut", &freq_hz, |f| hp(f) + lp(f))]
    }

    fn process(&mut self, io: &mut BlockIo<'_>) {
        let frames = io.left.len();
        let mut right = io.right.as_deref_mut();
        for i in 0..frames {
            let hp_gains = self.hp.begin_sample(self.fade_frames);
            let lp_gains = self.lp.begin_sample(self.fade_frames);
            if self.hp.is_off() && self.lp.is_off() {
                continue;
            }
            let x = self.hp.process(0, f64::from(io.left[i]), hp_gains);
            io.left[i] = self.lp.process(0, x, lp_gains) as f32;
            if let Some(sample) = right.as_deref_mut().and_then(|r| r.get_mut(i)) {
                let x = self.hp.process(1, f64::from(*sample), hp_gains);
                *sample = self.lp.process(1, x, lp_gains) as f32;
            }
        }
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    /// Copies each side's cascade memory per channel when both instances run the same slope and type on each side with
    /// no change running or waiting, and from's corners are settled; corners and coefficients stay self's.
    fn adopt_state(&mut self, from: &dyn Module) -> bool {
        let Some(from) = from.as_any().and_then(|any| any.downcast_ref::<Cut>()) else { return false };
        let pair_ok = |mine: &Side, theirs: &Side| {
            mine.is_steady()
                && theirs.is_steady()
                && theirs.corner.is_settled()
                && mine.slope == theirs.slope
                && mine.kind == theirs.kind
                && mine.shape == theirs.shape
        };
        if !pair_ok(&self.hp, &from.hp) || !pair_ok(&self.lp, &from.lp) {
            return false;
        }
        self.hp.state = from.hp.state;
        self.lp.state = from.lp.state;
        true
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
