//! The sidechain filter of gate and compressor: a Butterworth high-pass then low-pass on the detector path only
//! (dsp/CONTRACT.md, Shared DSP helpers). A slope change warm-starts the new cascade, then crossfades the detector
//! magnitudes |old| and |new| (a signed crossfade dips where the two differ in phase, and the detector would see a dip).
use crate::fade::Crossfade;
use crate::filters::{Alignment, Coefs, Corner, Shape, State, coefs, magnitude_db, prewarp, shape, tick};
use crate::module::{Curve, ParamInfo, ParamMeta, Scale, Unit, nearest_step, response_curve};

pub const KEY_SLOPE_STEPS: [f32; 4] = [0.0, 12.0, 24.0, 48.0];
pub const KEY_PARAMS: [ParamInfo; 4] = [
    ParamInfo { name: "sc_hp_hz", min: 20.0, max: 5000.0, default: 80.0 },
    ParamInfo { name: "sc_hp_slope", min: 0.0, max: 48.0, default: 0.0 },
    ParamInfo { name: "sc_lp_hz", min: 200.0, max: 20000.0, default: 12000.0 },
    ParamInfo { name: "sc_lp_slope", min: 0.0, max: 48.0, default: 0.0 },
];
pub const KEY_FADE_MS: f32 = 10.0;

/// The allowed values of a key param: KEY_SLOPE_STEPS for the slopes (1 and 3), none otherwise.
pub fn key_param_steps(index: usize) -> &'static [f32] {
    if index == 1 || index == 3 { &KEY_SLOPE_STEPS } else { &[] }
}

/// Key slope labels: one per KEY_SLOPE_STEPS entry, in order.
const KEY_SLOPE_LABELS: [(f32, &str); 4] = [(0.0, "Off"), (12.0, "12 dB/oct"), (24.0, "24 dB/oct"), (48.0, "48 dB/oct")];

/// How a UI shows key param `index` (0..4, KEY_PARAMS order): group "Sidechain".
pub fn key_param_meta(index: usize) -> ParamMeta {
    let (label, unit, scale, decimals, labels): (&'static str, Unit, Scale, u8, &'static [(f32, &'static str)]) = match index {
        0 => ("Key low cut", Unit::Hz, Scale::Log, 0, &[]),
        1 => ("Key low slope", Unit::DbPerOct, Scale::Linear, 0, &KEY_SLOPE_LABELS),
        2 => ("Key high cut", Unit::Hz, Scale::Log, 0, &[]),
        _ => ("Key high slope", Unit::DbPerOct, Scale::Linear, 0, &KEY_SLOPE_LABELS),
    };
    ParamMeta { group: "Sidechain", labels, ..ParamMeta::new(label, unit, scale, decimals) }
}

/// Where a slope change is: none, the new cascades warming up (frames left), or the crossfade to them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Idle,
    Warm(u32),
    Fade,
}

/// What a sample outputs: the new cascades, the old ones (warm-up), or the crossfade (old, new) of their magnitudes.
#[derive(Clone, Copy)]
enum Mix {
    New,
    Old,
    Fade(f64, f64),
}

/// One side (high-pass or low-pass) on both channels.
struct Side {
    high: bool,
    corner: Corner,
    /// The slope param (a step) and its shape; the running cascade's shape, coefficients and memory.
    slope: f32,
    wanted: Shape,
    shape: Shape,
    coefs: Coefs,
    state: [State; 2],
    /// While a change runs: the cascade being replaced.
    old_shape: Shape,
    old_coefs: Coefs,
    old_state: [State; 2],
}

fn key_shape(slope: f32) -> Shape {
    shape(slope, Alignment::Butterworth)
}

impl Side {
    fn new(high: bool, hz: f32) -> Self {
        let mut corner = Corner::new(hz);
        let shape = key_shape(0.0);
        let coefs = coefs(&shape, corner.next().0);
        Self {
            high,
            corner,
            slope: 0.0,
            wanted: shape,
            shape,
            coefs,
            state: [State::default(); 2],
            old_shape: shape,
            old_coefs: coefs,
            old_state: [State::default(); 2],
        }
    }

    /// libm: on a slope change only. `changing`: a slope change runs (the old cascade counts for the corner's rate).
    fn set_slope(&mut self, slope: f32, changing: bool) {
        self.slope = slope;
        self.wanted = key_shape(slope);
        self.sync_order(changing);
    }

    /// The corner's rate follows the largest order of the running, the wanted and (while a change runs) the old cascade.
    fn sync_order(&mut self, changing: bool) {
        let mut order = self.shape.order().max(self.wanted.order());
        if changing {
            order = order.max(self.old_shape.order());
        }
        self.corner.set_order(order);
    }

    /// True when the running cascade is not the wanted one (a Butterworth shape is fixed by its section counts).
    fn wants_change(&self) -> bool {
        self.wanted.firsts != self.shape.firsts || self.wanted.seconds != self.shape.seconds
    }

    /// The running cascade takes the wanted slope at once, cleared.
    fn take_slope(&mut self) {
        self.shape = self.wanted;
        self.coefs = coefs(&self.shape, self.coefs.g());
        self.state = [State::default(); 2];
        self.old_state = [State::default(); 2];
        self.sync_order(false);
    }

    /// Once per sample: moves the corner; the coefficients follow it (the old cascade's too while a change runs).
    #[inline]
    fn advance(&mut self, changing: bool) {
        let (g, moved) = self.corner.next();
        if moved {
            self.coefs = coefs(&self.shape, g);
            if changing {
                self.old_coefs = coefs(&self.old_shape, g);
            }
        }
    }

    /// A change starts: the running cascade becomes the old one and the wanted one starts cleared. Returns its warm-up.
    fn begin_change(&mut self) -> u32 {
        self.old_shape = self.shape;
        self.old_coefs = self.coefs;
        self.old_state = self.state;
        self.shape = self.wanted;
        self.coefs = coefs(&self.shape, self.coefs.g());
        self.state = [State::default(); 2];
        self.corner.warm_frames(&self.shape)
    }

    #[inline]
    fn tick(&mut self, channel: usize, x: f64) -> f64 {
        tick(&self.shape, &self.coefs, &mut self.state[channel], x, self.high)
    }

    #[inline]
    fn tick_old(&mut self, channel: usize, x: f64) -> f64 {
        tick(&self.old_shape, &self.old_coefs, &mut self.old_state[channel], x, self.high)
    }

    fn clear(&mut self, channel: usize) {
        self.state[channel].clear();
        self.old_state[channel].clear();
    }
}

/// The key filter of one module: both sides, up to two channels. A slope change on either side swaps both sides'
/// cascades together, so the old and the new path are each a whole high-pass then low-pass and the crossfade is of
/// their final magnitudes.
pub struct KeyFilter {
    hp: Side,
    lp: Side,
    change: Change,
    fade: Crossfade,
    fade_frames: u32,
}

fn frames(ms: f32, sample_rate: u32) -> u32 {
    (f64::from(ms) * f64::from(sample_rate) / 1000.0).round() as u32
}

impl KeyFilter {
    /// At 48 kHz with the KEY_PARAMS defaults until `prepare`.
    pub fn new() -> Self {
        Self {
            hp: Side::new(true, KEY_PARAMS[0].default),
            lp: Side::new(false, KEY_PARAMS[2].default),
            change: Change::Idle,
            fade: Crossfade::new(0),
            fade_frames: frames(KEY_FADE_MS, 48_000),
        }
    }

    /// Control thread. Settles everything.
    pub fn prepare(&mut self, sample_rate: u32) {
        self.fade_frames = frames(KEY_FADE_MS, sample_rate);
        self.hp.corner.prepare(sample_rate);
        self.lp.corner.prepare(sample_rate);
        self.reset();
    }

    fn side(&mut self, index: usize) -> &mut Side {
        if index < 2 { &mut self.hp } else { &mut self.lp }
    }

    /// The value set_param and load_param store: clamped, a slope on its nearest step (tie up); None for a non-finite
    /// value or an unknown index.
    fn value(index: usize, value: f32) -> Option<f32> {
        let info = KEY_PARAMS.get(index)?;
        if !value.is_finite() {
            return None;
        }
        Some(nearest_step(key_param_steps(index), value.clamp(info.min, info.max)))
    }

    /// Audio-safe. A corner moves over its ramp; a slope change warm-starts and crossfades.
    pub fn set_param(&mut self, index: usize, value: f32) {
        let Some(value) = Self::value(index, value) else { return };
        let changing = self.change != Change::Idle;
        let side = self.side(index);
        if index % 2 == 0 {
            side.corner.set_hz(value);
        } else if value != side.slope {
            side.set_slope(value, changing);
        }
    }

    /// Control thread. As set_param, but a corner snaps and a slope applies at once with no warm-up or fade (a change
    /// in progress ends: both sides take their wanted slopes, cleared).
    pub fn load_param(&mut self, index: usize, value: f32) {
        let Some(value) = Self::value(index, value) else { return };
        if index % 2 == 0 {
            let side = self.side(index);
            side.corner.snap(value);
            let g = side.corner.next().0;
            side.coefs = coefs(&side.shape, g);
            side.old_coefs = coefs(&side.old_shape, g);
        } else {
            let changing = self.change != Change::Idle;
            self.side(index).set_slope(value, changing);
            if self.change == Change::Idle {
                self.side(index).take_slope();
            } else {
                self.end_change();
            }
        }
    }

    /// Both sides take their wanted slopes at once, cleared; any change in progress ends.
    fn end_change(&mut self) {
        self.hp.take_slope();
        self.lp.take_slope();
        self.change = Change::Idle;
        self.fade = Crossfade::new(0);
    }

    pub fn param(&self, index: usize) -> f32 {
        match index {
            0 => self.hp.corner.hz_target(),
            1 => self.hp.slope,
            2 => self.lp.corner.hz_target(),
            3 => self.lp.slope,
            _ => 0.0,
        }
    }

    /// Control thread. The response of the key filter's target params (both sides, Butterworth) as a "Key filter" curve at
    /// `freq_hz`; None while both slopes are 0.
    pub fn curve(&self, sample_rate: u32, freq_hz: &[f64]) -> Option<Curve> {
        let side = |hz: f32, slope: f32, high: bool| {
            let shape = key_shape(slope);
            let g = prewarp(f64::from(hz), sample_rate);
            move |f: f64| if shape.is_empty() { 0.0 } else { magnitude_db(&shape, g, f, sample_rate, high) }
        };
        let (hp, lp) = (side(self.param(0), self.param(1), true), side(self.param(2), self.param(3), false));
        if self.param(1) == 0.0 && self.param(3) == 0.0 {
            return None;
        }
        Some(response_curve("Key filter", freq_hz, |f| hp(f) + lp(f)))
    }

    /// Audio-safe. Clears both channels, snaps the corners and ends any warm-up or fade.
    pub fn reset(&mut self) {
        for side in [&mut self.hp, &mut self.lp] {
            let target = side.corner.hz_target();
            side.corner.snap(target);
            side.coefs = coefs(&side.shape, side.corner.next().0);
        }
        self.end_change();
    }

    /// Audio-safe. Copies both channels' cascade states (high-pass and low-pass) from `from`; corners, slopes and
    /// coefficients stay self's. False (nothing changed) when either filter runs a warm-up or fade or wants a shape other
    /// than its running one, a corner of from is still moving, or the running shapes of the two differ.
    pub fn copy_state_from(&mut self, from: &KeyFilter) -> bool {
        let still = |k: &KeyFilter| k.change == Change::Idle && !k.hp.wants_change() && !k.lp.wants_change();
        if !still(self) || !still(from) || !from.hp.corner.is_settled() || !from.lp.corner.is_settled() {
            return false;
        }
        if self.hp.shape != from.hp.shape || self.lp.shape != from.lp.shape {
            return false;
        }
        self.hp.state = from.hp.state;
        self.lp.state = from.lp.state;
        true
    }

    /// Both slopes 0 and no warm-up or fade running: next returns its input unchanged.
    pub fn is_off(&self) -> bool {
        self.hp.shape.is_empty() && self.lp.shape.is_empty() && self.change == Change::Idle
    }

    /// Once per sample: move the corners, start a wanted slope change when none runs, step the warm-up or fade.
    #[inline]
    fn begin_sample(&mut self) -> Mix {
        let changing = self.change != Change::Idle;
        self.hp.advance(changing);
        self.lp.advance(changing);
        match self.change {
            Change::Idle if self.hp.wants_change() || self.lp.wants_change() => {
                let warm = self.hp.begin_change().max(self.lp.begin_change());
                self.change = Change::Warm(warm);
                self.step_warm(warm)
            }
            Change::Idle => Mix::New,
            Change::Warm(left) => self.step_warm(left),
            Change::Fade => {
                let (old, new) = self.fade.next();
                if !self.fade.is_active() {
                    self.change = Change::Idle;
                    self.hp.old_state = [State::default(); 2];
                    self.lp.old_state = [State::default(); 2];
                    self.hp.sync_order(false);
                    self.lp.sync_order(false);
                }
                Mix::Fade(f64::from(old), f64::from(new))
            }
        }
    }

    /// One warm-up sample with `left` frames left (this one included): the old cascades play.
    fn step_warm(&mut self, left: u32) -> Mix {
        if left <= 1 {
            self.change = Change::Fade;
            self.fade = Crossfade::new(self.fade_frames);
            self.fade.start();
        } else {
            self.change = Change::Warm(left - 1);
        }
        Mix::Old
    }

    /// Audio-safe. Filters entries 0..count (1 or 2) of x. Off: x unchanged. While a slope change fades, the output is
    /// the crossfade of the old and new magnitudes (callers use |output| only). A non-finite input counts as 0; a
    /// channel whose output is not finite is cleared and outputs 0, and an output past the f32 range is 0.
    pub fn next(&mut self, x: [f32; 2], count: usize) -> [f32; 2] {
        let mix = self.begin_sample();
        if self.is_off() {
            return x;
        }
        let mut out = x;
        for (channel, sample) in out.iter_mut().enumerate().take(count.min(2)) {
            let input = if sample.is_finite() { f64::from(*sample) } else { 0.0 };
            let new = self.lp.tick(channel, self.hp.tick(channel, input));
            let (y, finite) = match mix {
                Mix::New => (new, new.is_finite()),
                Mix::Old | Mix::Fade(..) => {
                    let old = self.lp.tick_old(channel, self.hp.tick_old(channel, input));
                    let y = if let Mix::Fade(a, b) = mix { a * old.abs() + b * new.abs() } else { old };
                    (y, old.is_finite() && new.is_finite())
                }
            };
            // A finite f64 past the f32 range would come out infinite: it counts as a lost sample too.
            *sample = if finite {
                Some(y as f32).filter(|y| y.is_finite()).unwrap_or(0.0)
            } else {
                self.hp.clear(channel);
                self.lp.clear(channel);
                0.0
            };
        }
        out
    }
}

impl Default for KeyFilter {
    fn default() -> Self {
        Self::new()
    }
}
