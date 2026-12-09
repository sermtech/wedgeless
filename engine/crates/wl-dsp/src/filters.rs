//! Butterworth and Linkwitz-Riley cascades of topology-preserving (TPT) sections in f64, shared by cut, the key filter
//! and the eq cut bands (dsp/CONTRACT.md, Shared DSP helpers). Prewarped corners, so a Butterworth corner is exactly
//! -3.01 dB and a Linkwitz-Riley corner -6.02 dB.
use crate::smooth::GAIN_SEGMENT;
use std::f64::consts::PI;

pub const MAX_FIRST_ORDER: usize = 2;
pub const MAX_SECOND_ORDER: usize = 8;
/// Corners are limited to this share of the sample rate.
pub const MAX_FREQ_SHARE: f64 = 0.45;
/// Warm start of a new cascade (cut, key filter, eq cut bands): it runs this long on the live input before it is heard.
pub const WARM_MS: f32 = 100.0;
/// The highest Butterworth order a slope can ask for.
const MAX_ORDER: usize = 16;
/// The longest warm start.
const WARM_MAX_S: f64 = 1.2;
/// The lowest corner prewarp accepts.
const MIN_HZ: f64 = 1e-3;
/// A corner's frequency ramp, the shortest a move takes.
const HZ_RAMP_MS: f32 = 20.0;
/// The lowest corner a ramp holds (a multiplicative ramp needs a positive frequency).
const MIN_RAMP_HZ: f32 = 1e-9;
/// The fastest a corner of filter order 1 moves; order n moves at most CORNER_OCTAVES_PER_S / n (6 dB/oct 96 octaves
/// per second, 96 dB/oct 6), so a steep cut swept across a loud tone does not overshoot (dsp/CONTRACT.md, Fix wave after
/// the verifier round, corner rate). A move takes HZ_RAMP_MS at least.
pub const CORNER_OCTAVES_PER_S: f64 = 96.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alignment {
    Butterworth,
    LinkwitzRiley,
}

/// A cascade: `firsts` first-order sections, then `seconds` second-order sections with damping k[j] = 1 / Q. `repeat` is
/// how often each pole appears (1 Butterworth, 2 Linkwitz-Riley), which lengthens the warm start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub firsts: usize,
    pub seconds: usize,
    pub k: [f64; MAX_SECOND_ORDER],
    pub repeat: u32,
}

impl Shape {
    /// No sections: tick returns its input.
    pub const EMPTY: Self = Self { firsts: 0, seconds: 0, k: [0.0; MAX_SECOND_ORDER], repeat: 1 };

    pub fn is_empty(&self) -> bool {
        self.firsts == 0 && self.seconds == 0
    }

    /// The filter order: firsts + 2 x seconds (6 dB/oct per order).
    pub fn order(&self) -> u32 {
        (self.firsts + 2 * self.seconds) as u32
    }
}

/// The Butterworth shape of an order (0..=16).
fn butterworth(order: usize) -> Shape {
    let mut shape = Shape { firsts: order % 2, seconds: order / 2, ..Shape::EMPTY };
    for j in 0..shape.seconds {
        shape.k[j] = 2.0 * ((2 * j + 1) as f64 * PI / (2 * order) as f64).sin();
    }
    shape
}

/// Audio-safe, but libm (sin): call it when a slope changes, not per sample. Butterworth: order round(slope_db / 6) clamped 0..=16. Linkwitz-Riley: that order rounded up
/// to even, as the Butterworth shape of half the order twice in series.
pub fn shape(slope_db: f32, alignment: Alignment) -> Shape {
    let order = ((slope_db / 6.0).round().max(0.0) as usize).min(MAX_ORDER);
    match alignment {
        Alignment::Butterworth => butterworth(order),
        Alignment::LinkwitzRiley => {
            let half = order.div_ceil(2);
            let base = butterworth(half);
            if base.is_empty() {
                return base;
            }
            let mut shape = Shape { firsts: 2 * base.firsts, seconds: 2 * base.seconds, repeat: 2, ..Shape::EMPTY };
            for j in 0..base.seconds {
                shape.k[j] = base.k[j];
                shape.k[base.seconds + j] = base.k[j];
            }
            shape
        }
    }
}

/// libm (tan). g = tan(pi * hz / fs), with hz clamped to 1e-3 ..= 0.45 fs.
pub fn prewarp(hz: f64, sample_rate: u32) -> f64 {
    let fs = f64::from(sample_rate.max(1));
    let hz = hz.max(MIN_HZ).min(MAX_FREQ_SHARE * fs);
    (PI * hz / fs).tan()
}

/// One second-order section's coefficients.
#[derive(Clone, Copy, Debug, Default)]
struct Section {
    k: f64,
    a1: f64,
    a2: f64,
    a3: f64,
}

/// The coefficients of a cascade for one g.
#[derive(Clone, Copy, Debug, Default)]
pub struct Coefs {
    g: f64,
    /// The first-order sections' g / (1 + g).
    first: f64,
    sections: [Section; MAX_SECOND_ORDER],
}

impl Coefs {
    /// The g these coefficients were made for.
    pub fn g(&self) -> f64 {
        self.g
    }
}

/// Audio-safe, no libm (one division, on a change only): the warm start of a new cascade in frames, long enough for its
/// slowest section to ring down 60 dB from a cleared start: clamp(round(6.9 Q_max / (pi hz) fs M), WARM_MS, 1.2 s) with
/// Q_max = 1 / min(k) of the shape (first-order sections count as k = 2, so an empty or first-order shape gets WARM_MS)
/// and M = shape.repeat (a repeated pole rings as t e^(-st), so Linkwitz-Riley needs twice as long).
pub fn warm_frames(shape: &Shape, hz: f64, sample_rate: u32) -> u32 {
    let fs = f64::from(sample_rate.max(1));
    let k_min = shape.k.iter().take(shape.seconds.min(MAX_SECOND_ORDER)).fold(2.0f64, |m, &k| m.min(k));
    let hz = hz.max(MIN_HZ).min(MAX_FREQ_SHARE * fs);
    let ring = 6.9 / (k_min * PI * hz) * fs * f64::from(shape.repeat);
    let floor = f64::from(WARM_MS) * fs / 1000.0;
    (ring.clamp(floor, WARM_MAX_S * fs) + 0.5) as u32
}

/// Audio-safe: one division per section.
pub fn coefs(shape: &Shape, g: f64) -> Coefs {
    let mut c = Coefs { g, first: g / (1.0 + g), ..Coefs::default() };
    for j in 0..shape.seconds.min(MAX_SECOND_ORDER) {
        let k = shape.k[j];
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        c.sections[j] = Section { k, a1, a2, a3: g * a2 };
    }
    c
}

/// The memory of one cascade on one channel.
#[derive(Clone, Copy, Debug, Default)]
pub struct State {
    first: [f64; MAX_FIRST_ORDER],
    sections: [[f64; 2]; MAX_SECOND_ORDER],
}

impl State {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_finite(&self) -> bool {
        self.first.iter().all(|s| s.is_finite()) && self.sections.iter().flatten().all(|s| s.is_finite())
    }
}

/// Audio-safe. One sample through the cascade as a high-pass (high true) or a low-pass: first-order sections first,
/// then the second-order sections in order.
#[inline]
pub fn tick(shape: &Shape, coefs: &Coefs, state: &mut State, x: f64, high: bool) -> f64 {
    let mut y = x;
    for s in state.first.iter_mut().take(shape.firsts.min(MAX_FIRST_ORDER)) {
        let v = (y - *s) * coefs.first;
        let low = v + *s;
        *s = low + v;
        y = if high { y - low } else { low };
    }
    for (c, m) in coefs.sections.iter().zip(state.sections.iter_mut()).take(shape.seconds.min(MAX_SECOND_ORDER)) {
        let v3 = y - m[1];
        let v1 = c.a1 * m[0] + c.a2 * v3;
        let v2 = m[1] + c.a2 * m[0] + c.a3 * v3;
        m[0] = 2.0 * v1 - m[0];
        m[1] = 2.0 * v2 - m[1];
        y = if high { y - c.k * v1 - v2 } else { v2 };
    }
    y
}

/// libm (tan, ln). The exact magnitude in dB of a cascade for the corner g = prewarp(corner after its 0.45 fs clamp), as
/// a high-pass (high true) or a low-pass at f_hz: per section the analog prototype at W = tan(pi f / fs) / g (a high-pass
/// at 1 / W), first order 1 / (1 + W^2) and second order 1 / ((1 - W^2)^2 + (k W)^2) in power, summed over the
/// sections of the shape (a Linkwitz-Riley shape already lists its repeated sections; `repeat` only lengthens the warm
/// start). Not floored: -inf is possible at f_hz 0 for a high-pass.
pub fn magnitude_db(shape: &Shape, g: f64, f_hz: f64, sample_rate: u32, high: bool) -> f64 {
    let fs = f64::from(sample_rate.max(1));
    let w = (PI * f_hz / fs).tan() / g;
    let w2 = if high { 1.0 / (w * w) } else { w * w };
    let mut db = -10.0 * shape.firsts.min(MAX_FIRST_ORDER) as f64 * (1.0 + w2).log10();
    for &k in shape.k.iter().take(shape.seconds.min(MAX_SECOND_ORDER)) {
        db -= 10.0 * ((1.0 - w2).powi(2) + k * k * w2).log10();
    }
    db
}

/// libm (log2), on a change only: the frames a corner move from `from` to `to` Hz takes at a filter order (0 counts as
/// 1): the HZ_RAMP_MS ramp, or longer so it moves at most CORNER_OCTAVES_PER_S / order.
pub fn corner_ramp_frames(from: f64, to: f64, sample_rate: u32, order: u32) -> u32 {
    let fs = f64::from(sample_rate.max(1));
    let floor = (f64::from(HZ_RAMP_MS) * fs / 1000.0).round();
    let octaves = (to.max(MIN_HZ) / from.max(MIN_HZ)).log2().abs();
    let rated = (octaves * f64::from(order.max(1)) / CORNER_OCTAVES_PER_S * fs).ceil();
    if rated.is_finite() { floor.max(rated) as u32 } else { floor as u32 }
}

/// A moving corner: the frequency follows a multiplicative ramp in f64 over corner_ramp_frames (20 ms, longer for a move
/// faster than the rate of its filter order; f64 so a long move does not drift and jump at its end), and g moves
/// linearly per sample between the prewarped values at segment ends (one tan per GAIN_SEGMENT samples), landing on
/// each exactly.
#[derive(Clone, Debug)]
pub struct Corner {
    /// The frequency now, its target, the per-sample factor and the samples left of the move.
    hz: f64,
    target: f32,
    factor: f64,
    remaining: u32,
    sample_rate: u32,
    g: f64,
    g_end: f64,
    step: f64,
    left: usize,
    /// The filter order the rate follows (set_order; 0, no sections: the HZ_RAMP_MS ramp only).
    order: u32,
    /// Set by `prepare`; before it a target applies at once.
    prepared: bool,
}

impl Corner {
    /// At 48 kHz until `prepare`.
    pub fn new(hz: f32) -> Self {
        let hz = if hz.is_finite() { hz.max(MIN_RAMP_HZ) } else { MIN_RAMP_HZ };
        let mut corner = Self {
            hz: f64::from(hz),
            target: hz,
            factor: 1.0,
            remaining: 0,
            sample_rate: 48_000,
            g: 0.0,
            g_end: 0.0,
            step: 0.0,
            left: 0,
            order: 0,
            prepared: false,
        };
        corner.settle();
        corner
    }

    /// Control thread. Settles on the target.
    pub fn prepare(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate;
        self.prepared = true;
        self.snap(self.target);
    }

    fn settle(&mut self) {
        self.g = prewarp(self.hz, self.sample_rate);
        self.g_end = self.g;
        self.step = 0.0;
        self.left = 0;
    }

    /// Audio-safe (libm log2 and powf, on a change only). A new target, reached over corner_ramp_frames from the current
    /// frequency; non-finite is ignored.
    pub fn set_hz(&mut self, hz: f32) {
        if !hz.is_finite() || hz.max(MIN_RAMP_HZ) == self.target {
            return;
        }
        self.move_to(hz.max(MIN_RAMP_HZ));
    }

    /// Audio-safe (libm log2 and powf, on an order change only). The filter order (firsts + 2 x seconds of the shape,
    /// the larger one while two cascades run) the corner's rate follows; a move under way is re-timed from the current
    /// corner.
    pub fn set_order(&mut self, order: u32) {
        if order == self.order {
            return;
        }
        self.order = order;
        if self.remaining > 0 {
            self.move_to(self.target);
        }
    }

    /// A move to hz from the current frequency over corner_ramp_frames; before `prepare`, at once.
    fn move_to(&mut self, hz: f32) {
        self.target = hz;
        if !self.prepared {
            self.hz = f64::from(hz);
            self.remaining = 0;
            return;
        }
        let frames = if self.order == 0 {
            (f64::from(HZ_RAMP_MS) * f64::from(self.sample_rate) / 1000.0).round() as u32
        } else {
            corner_ramp_frames(self.hz, f64::from(hz), self.sample_rate, self.order)
        };
        self.remaining = frames.max(1);
        self.factor = (f64::from(hz) / self.hz).powf(1.0 / f64::from(self.remaining));
    }

    /// At once (libm). Non-finite is ignored.
    pub fn snap(&mut self, hz: f32) {
        if !hz.is_finite() {
            return;
        }
        self.target = hz.max(MIN_RAMP_HZ);
        self.hz = f64::from(self.target);
        self.remaining = 0;
        self.settle();
    }

    pub fn hz_target(&self) -> f32 {
        self.target
    }

    /// Audio-safe. True when the corner is at its target and no segment is left.
    pub fn is_settled(&self) -> bool {
        self.remaining == 0 && self.left == 0
    }

    /// Audio-safe, no libm: warm_frames of a new cascade of this shape at the lower of the current and target corner.
    pub fn warm_frames(&self, shape: &Shape) -> u32 {
        warm_frames(shape, self.hz.min(f64::from(self.target)), self.sample_rate)
    }

    /// The frequency one segment on: GAIN_SEGMENT samples of the ramp, the last sample of a move exactly the target.
    fn advance_segment(&mut self) -> f64 {
        for _ in 0..GAIN_SEGMENT {
            if self.remaining == 0 {
                break;
            }
            self.remaining -= 1;
            self.hz = if self.remaining == 0 { f64::from(self.target) } else { self.hz * self.factor };
        }
        self.hz
    }

    /// Audio-safe. The g of this sample and whether it moves (the caller recomputes its Coefs then). Settled: the stored
    /// g and false.
    #[inline]
    pub fn next(&mut self) -> (f64, bool) {
        if self.left == 0 {
            if self.remaining == 0 {
                return (self.g, false);
            }
            self.g_end = prewarp(self.advance_segment(), self.sample_rate);
            self.step = (self.g_end - self.g) / GAIN_SEGMENT as f64;
            self.left = GAIN_SEGMENT;
        }
        self.left -= 1;
        self.g = if self.left == 0 { self.g_end } else { self.g + self.step };
        (self.g, true)
    }
}
