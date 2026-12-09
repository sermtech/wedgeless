//! The reverb module: one 8-line feedback delay network (FDN), wet only, zero latency (dsp/CONTRACT.md, FX targets,
//! "reverb (wet only, zero latency)"). Flavors hall (null), room and plate pick the line, diffuser and early-reflection tables.
//!
//! Sources (ideas, implemented here; no code copied):
//! - FDN with per-line absorption that sets T60 (Jot and Chaigne, AES 90th Convention, 1991). The meaning of the decay, low
//!   decay, crossover and damping params follows the published parameter documentation of zita-rev1 (documentation only).
//! - The multichannel diffuser (delays, Hadamard mix, polarity flips) and the Householder feedback matrix follow the design
//!   Geraint Luff described in "Let's write a reverb" (Signalsmith Audio, 2021), implemented from the description.
//! - Catmull-Rom reads (interp.rs), the crossfaded predelay tap (fade.rs) and the rotation oscillator are textbook.
//!
//! Per sample: predelay (whole-sample tap, crossfaded on a change), input cuts (12 dB/oct Butterworth), early reflections,
//! diffuser, FDN (read, absorb, Householder, write), output from each line's raw read (before absorption) plus the early
//! reflections, then the width. A tail gate clears every line once the input and the tail stay below 1e-10, so an idle reverb
//! costs almost nothing and outputs exact zeros.
use crate::error::DspError;
use crate::fade::Crossfade;
use crate::filters::{Alignment, Coefs, Corner, Shape, State, coefs, magnitude_db, prewarp, shape, tick};
use crate::interp::{CubicTap, FracLine};
use crate::matrix::{hadamard8, householder8};
use crate::model::ParamMap;
use crate::module::{
    BlockIo, Curve, Module, ParamInfo, ParamMeta, ProcessConfig, Scale, Unit, curve_axes, parse_state, response_curve,
};
use crate::settle;
use crate::smooth::{GAIN_SEGMENT, SmoothKind, Smoother};
use std::collections::BTreeMap;
use std::f64::consts::{SQRT_2, TAU};

const NAME: &str = "reverb";
/// The output scale of the FDN lines (dsp/CONTRACT.md, reverb step 6, revision 15b): k_i = K_OUT sqrt(1 - g_m,i^2) on each
/// line's raw read. Test R3 records the measured wet level span at this value.
pub const K_OUT: f64 = 0.60;
/// The predelay tap crossfade.
pub const TAP_FADE_MS: f64 = 50.0;
/// The ramp of dB, ms, percent (Linear) and Hz (Multiplicative) params.
const SMOOTH_MS: f32 = 20.0;
/// The tail gate's silence level.
pub const QUIET: f32 = 1e-10;
/// An input-cut output below this (far under QUIET, far over the f32 denormal range) is 0; once the predelay output is 0 too, the
/// cut memory is cleared, so a decaying cut never feeds denormals into the diffuser and lines.
const FLUSH: f64 = 1e-30;
const MAX_PREDELAY_MS: f64 = 250.0;
const MAX_SIZE: f64 = 2.0;
const MAX_DEPTH_MS: f64 = 0.5;
/// How far the longest line's length moves per sample while size moves (just under 0.01, so rounding never passes it).
pub const SIZE_RATE: f64 = 0.01 * (1.0 - 1e-9);
/// early_db at or below this is off (gain exactly 0).
const EARLY_OFF_DB: f32 = -60.0;
const CUT_SLOPE_DB: f32 = 12.0;
/// The modulation rate spread across the lines: rate x (1 + SPREAD x (i - 3.5) / 3.5).
const MOD_SPREAD: f64 = 0.07;
/// The output polarities of each line (orthogonal patterns).
const SIGN_L: [f64; 8] = [1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0];
const SIGN_R: [f64; 8] = [1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0];
/// The diffuser's input polarities: v[k] is negated for k in {2, 3, 6, 7}.
const SIGN_IN: [f32; 8] = [1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0];
const ER_GAINS: [f32; 8] = [0.84, 0.71, 0.62, 0.53, 0.45, 0.38, 0.32, 0.27];
const MAX_STAGES: usize = 4;
/// Per diffuser stage s and channel k: popcount(k + s) is odd (that channel of the mix is negated).
const FLIP: [[u32; 8]; MAX_STAGES] = {
    let mut flip = [[0u32; 8]; MAX_STAGES];
    let mut s = 0;
    while s < MAX_STAGES {
        let mut k = 0;
        while k < 8 {
            // The f32 sign bit where the channel is negated (xor of the bits is the negation, branch-free).
            flip[s][k] = if (k + s).count_ones() % 2 == 1 { 0x8000_0000 } else { 0 };
            k += 1;
        }
        s += 1;
    }
    flip
};

pub const DECAY: usize = 0;
pub const PREDELAY: usize = 1;
pub const SIZE: usize = 2;
pub const LOW_DECAY: usize = 3;
pub const LOW_XOVER: usize = 4;
pub const DAMPING: usize = 5;
pub const DIFFUSION: usize = 6;
pub const MOD_DEPTH: usize = 7;
pub const MOD_RATE: usize = 8;
pub const EARLY: usize = 9;
pub const LOWCUT: usize = 10;
pub const HIGHCUT: usize = 11;
pub const WIDTH: usize = 12;

const PARAMS: [ParamInfo; 13] = [
    ParamInfo { name: "decay_ms", min: 100.0, max: 10000.0, default: 1600.0 },
    ParamInfo { name: "predelay_ms", min: 0.0, max: 250.0, default: 10.0 },
    ParamInfo { name: "size_pct", min: 50.0, max: 200.0, default: 100.0 },
    ParamInfo { name: "low_decay_pct", min: 25.0, max: 400.0, default: 120.0 },
    ParamInfo { name: "low_xover_hz", min: 100.0, max: 1000.0, default: 300.0 },
    ParamInfo { name: "damping_hz", min: 1000.0, max: 20000.0, default: 6000.0 },
    ParamInfo { name: "diffusion_pct", min: 0.0, max: 100.0, default: 70.0 },
    ParamInfo { name: "mod_depth_ms", min: 0.0, max: 0.5, default: 0.05 },
    ParamInfo { name: "mod_rate_hz", min: 0.05, max: 3.0, default: 0.5 },
    ParamInfo { name: "early_db", min: -60.0, max: 0.0, default: -6.0 },
    ParamInfo { name: "lowcut_hz", min: 20.0, max: 1000.0, default: 100.0 },
    ParamInfo { name: "highcut_hz", min: 1000.0, max: 20000.0, default: 12000.0 },
    ParamInfo { name: "width_pct", min: 0.0, max: 150.0, default: 100.0 },
];
const EARLY_LABELS: [(f32, &str); 1] = [(-60.0, "Off")];
const FLAVORS: [&str; 3] = ["hall", "room", "plate"];

/// The network a flavor picks; null is hall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    Hall,
    Room,
    Plate,
}

impl Flavor {
    /// None for a name that is not a reverb flavor; a null flavor is hall.
    pub fn from_name(name: Option<&str>) -> Option<Self> {
        match name {
            None | Some("hall") => Some(Self::Hall),
            Some("room") => Some(Self::Room),
            Some("plate") => Some(Self::Plate),
            Some(_) => None,
        }
    }

    /// The seed offset of the diffuser's xorshift32 stream (hall 0, room 1, plate 2).
    fn index(self) -> u32 {
        match self {
            Self::Hall => 0,
            Self::Room => 1,
            Self::Plate => 2,
        }
    }

    fn table(self) -> &'static Table {
        match self {
            Self::Hall => &HALL,
            Self::Room => &ROOM,
            Self::Plate => &PLATE,
        }
    }
}

/// A flavor's values in ms at size 100 % (scaled by fs / 48000 through ms x fs / 1000).
pub struct Table {
    pub lines_ms: [f64; 8],
    pub stages_ms: &'static [f64],
    /// Early reflection times L and R; None for the plate.
    pub early_ms: Option<[[f64; 8]; 2]>,
}

pub const HALL: Table = Table {
    lines_ms: [31.7, 37.1, 41.9, 47.3, 53.9, 59.3, 67.1, 73.7],
    stages_ms: &[8.0, 12.0, 17.0, 23.0],
    early_ms: Some([[7.3, 11.9, 17.1, 23.3, 31.1, 39.7, 51.1, 63.7], [8.9, 13.7, 19.3, 25.9, 33.7, 43.1, 54.7, 67.9]]),
};
pub const ROOM: Table = Table {
    lines_ms: [11.3, 12.9, 14.6, 16.4, 18.1, 20.3, 22.7, 25.1],
    stages_ms: &[4.0, 6.0, 9.0],
    early_ms: Some([[3.1, 5.3, 7.9, 10.7, 13.9, 17.3, 21.1, 25.7], [3.7, 6.1, 8.3, 11.9, 14.7, 18.9, 22.3, 27.1]]),
};
pub const PLATE: Table = Table {
    lines_ms: [7.1, 8.9, 10.7, 12.7, 14.9, 17.3, 19.7, 22.1],
    stages_ms: &[3.0, 5.0, 7.0, 11.0],
    early_ms: None,
};

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn xorshift32(x: &mut u32) -> u32 {
    *x ^= *x << 13;
    *x ^= *x >> 17;
    *x ^= *x << 5;
    *x
}

fn samples(ms: f64, fs: f64) -> f64 {
    ms * fs / 1000.0
}

/// The predelay tap: max(1, round(predelay_ms x fs / 1000)) whole samples.
fn tap_of(predelay_ms: f32, sample_rate: u32) -> usize {
    (samples(f64::from(predelay_ms), f64::from(sample_rate)).round() as usize).max(1)
}

fn early_gain(db: f32) -> f32 {
    if db <= EARLY_OFF_DB { 0.0 } else { 10f32.powf(db / 20.0) }
}

/// Control thread. Everything about a flavor at one sample rate, in samples.
#[derive(Clone, Debug, PartialEq)]
pub struct Geometry {
    /// The FDN line lengths at size 100 %: coprime, in table order.
    pub base: [usize; 8],
    pub stages: usize,
    /// D_s,k of each diffuser stage s and channel k.
    pub diffuser: [[usize; 8]; MAX_STAGES],
    /// Per stage: the mean over k of the signed Hadamard diagonal, sign_s,k x (-1)^popcount(k) / sqrt(8), so a stage's energy
    /// gain on lag-decorrelated channels is d^2 + (1 - d)^2 + 2 d (1 - d) x this.
    pub stage_rho: [f64; MAX_STAGES],
    /// The early reflection times L and R at size 100 %; all 0 for the plate.
    pub early: [[f64; 8]; 2],
    pub has_early: bool,
    pub predelay_capacity: usize,
    pub line_capacity: [usize; 8],
    pub early_capacity: usize,
    /// The size change per sample that moves the longest line by SIZE_RATE samples.
    pub size_step: f64,
    /// Q, in samples, the tail gate waits for: predelay capacity + diffuser stage maxima + the longest early tap at size 200 %.
    pub gate_samples: usize,
}

impl Geometry {
    pub fn new(flavor: Flavor, sample_rate: u32) -> Self {
        let fs = f64::from(sample_rate);
        let table = flavor.table();
        let mut base = [0usize; 8];
        for i in 0..8 {
            let mut n = (samples(table.lines_ms[i], fs).round() as usize).max(2);
            while base[..i].iter().any(|&b| gcd(b, n) > 1) {
                n += 1;
            }
            base[i] = n;
        }
        let mut diffuser = [[1usize; 8]; MAX_STAGES];
        let mut rng = 0x5EED_0000u32 + flavor.index();
        let stages = table.stages_ms.len().min(MAX_STAGES);
        for (s, row) in diffuser.iter_mut().enumerate().take(stages) {
            let max = samples(table.stages_ms[s], fs);
            for (k, d) in row.iter_mut().enumerate() {
                let j = f64::from(xorshift32(&mut rng)) / 4_294_967_296.0;
                *d = ((max * (k as f64 + 1.0 + j) / 9.0).round() as usize).max(1);
            }
        }
        let mut stage_rho = [0.0f64; MAX_STAGES];
        for (s, rho) in stage_rho.iter_mut().enumerate() {
            let sum: f64 = (0..8usize)
                .map(|k| {
                    let flip = if (k + s).count_ones() % 2 == 1 { -1.0 } else { 1.0 };
                    let diagonal = if k.count_ones() % 2 == 1 { -1.0 } else { 1.0 };
                    flip * diagonal
                })
                .sum();
            *rho = sum / 8.0 / 8f64.sqrt();
        }
        let (early, has_early) = match table.early_ms {
            Some(ms) => (ms.map(|side| side.map(|t| samples(t, fs))), true),
            None => ([[0.0; 8]; 2], false),
        };
        let longest_early = early.iter().flatten().fold(0.0f64, |m, &t| m.max(t)) * MAX_SIZE;
        let depth = samples(MAX_DEPTH_MS, fs);
        let predelay_capacity = samples(MAX_PREDELAY_MS, fs).round() as usize + 4;
        let line_capacity = base.map(|b| (b as f64 * MAX_SIZE + depth).ceil() as usize + 4);
        let early_capacity = longest_early.ceil() as usize + 4;
        let longest = base.iter().copied().max().unwrap_or(1) as f64;
        let stage_sum: usize = table.stages_ms.iter().map(|&ms| samples(ms, fs).round() as usize).sum();
        Self {
            base,
            stages,
            diffuser,
            stage_rho,
            early,
            has_early,
            predelay_capacity,
            line_capacity,
            early_capacity,
            size_step: SIZE_RATE / longest,
            gate_samples: predelay_capacity + stage_sum + longest_early.ceil() as usize,
        }
    }
}

/// One line's loop filter: a second-order low shelf (g_l at DC, g_m high) then a one-pole low pass; k scales the line's raw
/// read (before this filter) into the output.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Absorb {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    c: f64,
    k: f64,
}

/// libm. Jot absorption for a line of nominal length len (samples): g(T) = 10^(-3 len / (T fs / 1000)).
fn absorb_for(fs: f64, len: f64, decay_ms: f64, low_pct: f64, xover_hz: f64, damping_hz: f64) -> Absorb {
    let g = |t_ms: f64| 10f64.powf(-3.0 * len / (t_ms * fs / 1000.0));
    let (gm, gl, gh) = (g(decay_ms), g(decay_ms * low_pct / 100.0), g(decay_ms / 2.0));
    // Second-order shelf (bilinear, slope S = 1: monotonic, so |H| stays between g_l and g_m), the gain at its midpoint
    // frequency halfway in dB; DC gain A^2 = g_l / g_m, then scaled by g_m.
    let a = (gl / gm).sqrt();
    let w0 = TAU * xover_hz.min(0.45 * fs) / fs;
    let (cw, sw) = (w0.cos(), w0.sin());
    let sa = a.sqrt() * sw * SQRT_2;
    let a0 = (a + 1.0) + (a - 1.0) * cw + sa;
    let b0 = gm * a * ((a + 1.0) - (a - 1.0) * cw + sa) / a0;
    let b1 = gm * 2.0 * a * ((a - 1.0) - (a + 1.0) * cw) / a0;
    let b2 = gm * a * ((a + 1.0) - (a - 1.0) * cw - sa) / a0;
    let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cw) / a0;
    let a2 = ((a + 1.0) + (a - 1.0) * cw - sa) / a0;
    // |(1 - c) / (1 - c e^-jw)| = r at the damping frequency: the root of (1 - r^2) c^2 - 2 (1 - r^2 cos w) c + (1 - r^2) in [0, 1),
    // written as b / (a + sqrt(a^2 - b^2)) (the product of the two roots is 1), which keeps its precision when r is near 1.
    let c = if damping_hz >= 0.45 * fs {
        0.0
    } else {
        let r = gh / gm;
        let w = TAU * damping_hz / fs;
        let a = 1.0 - r * r * w.cos();
        let b = 1.0 - r * r;
        b / (a + (a * a - b * b).max(0.0).sqrt())
    };
    // k scales the raw read r_i (step 6): a line holding sigma^2 / (1 - g_m^2) at mid frequencies gives K_OUT^2 sigma^2 for every
    // decay. The tap is taken before absorption, so the band below low_xover_hz is not scaled by g_l / g_m on top of its longer
    // decay (revision 15b; the revision 15 tap on the absorbed value with / g_m gave +40.3 dB at 60 Hz at an in-range corner).
    Absorb { b0, b1, b2, a1, a2, c, k: K_OUT * (1.0 - gm * gm).max(0.0).sqrt() }
}

/// The audio state, allocated at prepare.
struct Run {
    sample_rate: u32,
    geo: Geometry,
    predelay: [FracLine; 2],
    tap: usize,
    tap_old: usize,
    /// tap_of(want_for) (revision 15c perf pass: rounded once per predelay value, not per sample); want_for holds the f32
    /// bits of the predelay it was made for, NaN until the first sample.
    want: usize,
    want_for: u32,
    fade: Crossfade,
    cut_shape: Shape,
    hp: Coefs,
    lp: Coefs,
    /// [high-pass, low-pass][channel].
    cut: [[State; 2]; 2],
    early_line: [FracLine; 2],
    /// The early taps' reads at early_size (revision 15c perf pass: computed once per size value, read bit-exact as
    /// read_cubic); early_size NaN until the first sample.
    early_taps: [[CubicTap; 8]; 2],
    early_size: f64,
    /// Each diffuser stage's energy normalisation at norm_diffusion (NaN until the first sample).
    norm: [f32; MAX_STAGES],
    norm_diffusion: f32,
    /// stage x 8 + channel.
    diffuser: Vec<FracLine>,
    lines: [FracLine; 8],
    absorb: [Absorb; 8],
    /// Per line: shelf x1, x2, y1, y2, low-pass y1.
    memory: [[f64; 5]; 8],
    /// Per line: cos and sin of phi_i, and the per-sample rotation.
    osc: [[f64; 2]; 8],
    rot: [[f64; 2]; 8],
    /// Samples left in the running GAIN_SEGMENT.
    segment_left: usize,
    early_gain: f32,
    early_step: f32,
    early_end: f32,
    size_moved: bool,
    idle: bool,
    quiet: usize,
    /// The read position of each line at the last processed sample.
    reads: [f64; 8],
}

impl Run {
    fn new(geo: Geometry, sample_rate: u32) -> Self {
        let fade_frames = samples(TAP_FADE_MS, f64::from(sample_rate)).round() as u32;
        let diffuser = (0..geo.stages * 8).map(|i| FracLine::new(geo.diffuser[i / 8][i % 8].max(4))).collect();
        let cut_shape = shape(CUT_SLOPE_DB, Alignment::Butterworth);
        Self {
            sample_rate,
            predelay: std::array::from_fn(|_| FracLine::new(geo.predelay_capacity)),
            tap: 1,
            tap_old: 1,
            want: 1,
            want_for: f32::NAN.to_bits(),
            fade: Crossfade::new(fade_frames),
            cut_shape,
            hp: coefs(&cut_shape, 0.1),
            lp: coefs(&cut_shape, 0.1),
            cut: [[State::default(); 2]; 2],
            early_line: std::array::from_fn(|_| FracLine::new(geo.early_capacity)),
            early_taps: [[CubicTap::default(); 8]; 2],
            early_size: f64::NAN,
            norm: [1.0; MAX_STAGES],
            norm_diffusion: f32::NAN,
            diffuser,
            lines: std::array::from_fn(|i| FracLine::new(geo.line_capacity[i])),
            absorb: [Absorb::default(); 8],
            memory: [[0.0; 5]; 8],
            osc: [[1.0, 0.0]; 8],
            rot: [[1.0, 0.0]; 8],
            segment_left: 0,
            early_gain: 0.0,
            early_step: 0.0,
            early_end: 0.0,
            size_moved: false,
            idle: true,
            quiet: geo.gate_samples,
            reads: [0.0; 8],
            geo,
        }
    }

    /// Audio-safe. Every line, filter memory and oscillator back to the reset state.
    fn clear(&mut self) {
        for line in self.predelay.iter_mut().chain(self.early_line.iter_mut()).chain(self.lines.iter_mut()) {
            line.reset();
        }
        for line in &mut self.diffuser {
            line.reset();
        }
        self.cut = [[State::default(); 2]; 2];
        self.memory = [[0.0; 5]; 8];
        for (i, osc) in self.osc.iter_mut().enumerate() {
            let phi = TAU * i as f64 / 8.0;
            *osc = [phi.cos(), phi.sin()];
        }
        self.segment_left = 0;
        self.quiet = self.geo.gate_samples;
    }

    /// The same flavor and sample rate: every buffer has the same size.
    fn same_sizes(&self, other: &Run) -> bool {
        self.sample_rate == other.sample_rate && self.geo == other.geo
    }
}

pub struct Reverb {
    flavor: Flavor,
    /// The target of each param (the value set last, clamped).
    targets: [f32; 13],
    decay: Smoother,
    low_decay: Smoother,
    xover: Smoother,
    damping: Smoother,
    diffusion: Smoother,
    depth: Smoother,
    rate: Smoother,
    early: Smoother,
    width: Smoother,
    lowcut: Corner,
    highcut: Corner,
    /// The size now, as a factor (1.0 = 100 %).
    size: f64,
    config: Option<ProcessConfig>,
    run: Option<Run>,
}

impl Default for Reverb {
    fn default() -> Self {
        Self::new()
    }
}

impl Reverb {
    /// A hall (the null flavor), not prepared.
    pub fn new() -> Self {
        Self::with_flavor(Flavor::Hall)
    }

    pub fn with_flavor(flavor: Flavor) -> Self {
        let d = |i: usize| PARAMS[i].default;
        let mut lowcut = Corner::new(d(LOWCUT));
        let mut highcut = Corner::new(d(HIGHCUT));
        let order = shape(CUT_SLOPE_DB, Alignment::Butterworth).order();
        lowcut.set_order(order);
        highcut.set_order(order);
        Self {
            flavor,
            targets: PARAMS.map(|p| p.default),
            decay: Smoother::new(SmoothKind::Linear, d(DECAY)),
            low_decay: Smoother::new(SmoothKind::Linear, d(LOW_DECAY)),
            xover: Smoother::new(SmoothKind::Multiplicative, d(LOW_XOVER)),
            damping: Smoother::new(SmoothKind::Multiplicative, d(DAMPING)),
            diffusion: Smoother::new(SmoothKind::Linear, d(DIFFUSION)),
            depth: Smoother::new(SmoothKind::Linear, d(MOD_DEPTH)),
            rate: Smoother::new(SmoothKind::Multiplicative, d(MOD_RATE)),
            early: Smoother::new(SmoothKind::Linear, d(EARLY)),
            width: Smoother::new(SmoothKind::Linear, d(WIDTH)),
            lowcut,
            highcut,
            size: f64::from(d(SIZE)) / 100.0,
            config: None,
            run: None,
        }
    }

    pub fn flavor(&self) -> Flavor {
        self.flavor
    }

    /// Control thread (allocates when prepared: the network is rebuilt and cleared). A flavor change is a structural edit
    /// (dsp/CONTRACT.md): the graph builds a new instance; this is how the instance learns its flavor. An unknown name changes
    /// nothing and is BadValue.
    pub fn set_flavor(&mut self, flavor: Option<&str>) -> Result<(), DspError> {
        let Some(flavor) = Flavor::from_name(flavor) else {
            return Err(DspError::BadValue { what: format!("{NAME}.flavor"), value: format!("{flavor:?}") });
        };
        self.flavor = flavor;
        if let Some(config) = self.config {
            self.prepare(&config)?;
        }
        Ok(())
    }

    /// The geometry of the prepared network (None before prepare).
    pub fn geometry(&self) -> Option<&Geometry> {
        self.run.as_ref().map(|run| &run.geo)
    }

    /// True while a predelay tap crossfade runs.
    pub fn is_tap_fading(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.fade.is_active())
    }

    /// True while size has not reached its target.
    pub fn is_size_moving(&self) -> bool {
        self.size != self.size_target()
    }

    /// True while the tail gate holds the network cleared (output exact zeros).
    pub fn is_idle(&self) -> bool {
        self.run.as_ref().is_none_or(|run| run.idle)
    }

    /// The read position (samples) of each FDN line at the last processed sample: len_i + m_i.
    pub fn line_reads(&self) -> [f64; 8] {
        self.run.as_ref().map_or([0.0; 8], |run| run.reads)
    }

    fn size_target(&self) -> f64 {
        f64::from(self.targets[SIZE]) / 100.0
    }

    fn smoothers(&mut self) -> [&mut Smoother; 9] {
        [
            &mut self.decay,
            &mut self.low_decay,
            &mut self.xover,
            &mut self.damping,
            &mut self.diffusion,
            &mut self.depth,
            &mut self.rate,
            &mut self.early,
            &mut self.width,
        ]
    }

    fn smoother(&mut self, index: usize) -> Option<&mut Smoother> {
        match index {
            DECAY => Some(&mut self.decay),
            LOW_DECAY => Some(&mut self.low_decay),
            LOW_XOVER => Some(&mut self.xover),
            DAMPING => Some(&mut self.damping),
            DIFFUSION => Some(&mut self.diffusion),
            MOD_DEPTH => Some(&mut self.depth),
            MOD_RATE => Some(&mut self.rate),
            EARLY => Some(&mut self.early),
            WIDTH => Some(&mut self.width),
            _ => None,
        }
    }

    /// Every param moving toward a target: smoothers, corners, size and the predelay tap.
    fn all_settled(&self) -> bool {
        let smoothers = [
            &self.decay,
            &self.low_decay,
            &self.xover,
            &self.damping,
            &self.diffusion,
            &self.depth,
            &self.rate,
            &self.early,
            &self.width,
        ];
        smoothers.iter().all(|s| s.is_settled())
            && self.lowcut.is_settled()
            && self.highcut.is_settled()
            && !self.is_size_moving()
            && self.run.as_ref().is_none_or(|run| !run.fade.is_active() && run.tap == tap_of(self.targets[PREDELAY], run.sample_rate))
    }

    /// Audio-safe (libm). Every smoother, corner, the size and the predelay tap at its target, coefficients to match.
    fn snap_all(&mut self) {
        for s in self.smoothers() {
            s.snap(s.target());
        }
        self.lowcut.snap(self.lowcut.hz_target());
        self.highcut.snap(self.highcut.hz_target());
        self.size = self.size_target();
        let predelay = self.targets[PREDELAY];
        if let Some(run) = self.run.as_mut() {
            run.tap = tap_of(predelay, run.sample_rate);
            run.tap_old = run.tap;
            run.fade = Crossfade::new(samples(TAP_FADE_MS, f64::from(run.sample_rate)).round() as u32);
        }
        self.update_cut_coefs();
        self.update_absorb();
        self.update_rotation();
        let gain = early_gain(self.early.current());
        if let Some(run) = self.run.as_mut() {
            run.early_gain = gain;
            run.early_end = gain;
            run.early_step = 0.0;
            run.size_moved = false;
        }
    }

    fn update_cut_coefs(&mut self) {
        let (g_hp, _) = self.lowcut.next();
        let (g_lp, _) = self.highcut.next();
        if let Some(run) = self.run.as_mut() {
            run.hp = coefs(&run.cut_shape, g_hp);
            run.lp = coefs(&run.cut_shape, g_lp);
        }
    }

    /// libm. The absorption of every line from the current smoother values and size.
    fn update_absorb(&mut self) {
        let (decay, low) = (f64::from(self.decay.current()), f64::from(self.low_decay.current()));
        let (xover, damping) = (f64::from(self.xover.current()), f64::from(self.damping.current()));
        let size = self.size;
        if let Some(run) = self.run.as_mut() {
            let fs = f64::from(run.sample_rate);
            for (absorb, &base) in run.absorb.iter_mut().zip(&run.geo.base) {
                *absorb = absorb_for(fs, base as f64 * size, decay, low, xover, damping);
            }
        }
    }

    /// libm. The per-sample rotation of each line's modulation oscillator from the current rate.
    fn update_rotation(&mut self) {
        let rate = f64::from(self.rate.current());
        if let Some(run) = self.run.as_mut() {
            let fs = f64::from(run.sample_rate);
            for (i, rot) in run.rot.iter_mut().enumerate() {
                let w = TAU * rate * (1.0 + MOD_SPREAD * (i as f64 - 3.5) / 3.5) / fs;
                *rot = [w.cos(), w.sin()];
            }
        }
    }

    /// Once per GAIN_SEGMENT while running: the slow smoothers step a segment on, coefficients follow (libm only here), the
    /// early gain gets its segment ramp and the oscillators are renormalised.
    fn begin_segment(&mut self) {
        let absorb_moving = !(self.decay.is_settled() && self.low_decay.is_settled() && self.xover.is_settled() && self.damping.is_settled());
        let rate_moving = !self.rate.is_settled();
        self.decay.advance_segment();
        self.low_decay.advance_segment();
        self.xover.advance_segment();
        self.damping.advance_segment();
        self.rate.advance_segment();
        let early_end = early_gain(self.early.advance_segment());
        let size_moved = self.run.as_ref().is_some_and(|run| run.size_moved);
        if absorb_moving || size_moved {
            self.update_absorb();
        }
        if rate_moving {
            self.update_rotation();
        }
        let Some(run) = self.run.as_mut() else { return };
        run.size_moved = false;
        run.early_end = early_end;
        run.early_step = (early_end - run.early_gain) / GAIN_SEGMENT as f32;
        for osc in &mut run.osc {
            let norm = (osc[0] * osc[0] + osc[1] * osc[1]).sqrt();
            if norm > 0.0 && norm.is_finite() {
                osc[0] /= norm;
                osc[1] /= norm;
            }
        }
        run.segment_left = GAIN_SEGMENT;
    }

    /// One stereo (or mono) sample through the running network. Returns the output pair and whether any monitored value
    /// (input-cut output, FDN read, early tap) reached QUIET.
    #[inline]
    fn step_sample(&mut self, xl: f32, xr: f32) -> (f32, f32, bool) {
        if self.run.as_ref().is_some_and(|run| run.segment_left == 0) {
            self.begin_segment();
        }
        // Size: a linear slew limited so the longest line moves at most SIZE_RATE samples per sample.
        let size_target = self.size_target();
        let size_moved = self.size != size_target;
        if size_moved {
            let step = self.run.as_ref().map_or(1.0, |run| run.geo.size_step);
            let diff = size_target - self.size;
            self.size = if diff.abs() <= step { size_target } else { self.size + step.copysign(diff) };
        }
        let (g_hp, hp_moved) = self.lowcut.next();
        let (g_lp, lp_moved) = self.highcut.next();
        let diffusion = self.diffusion.next() / 100.0;
        let depth_ms = f64::from(self.depth.next());
        let width = self.width.next() / 100.0;
        let size = self.size;
        let predelay = self.targets[PREDELAY];
        let Some(run) = self.run.as_mut() else { return (0.0, 0.0, false) };
        if run.want_for != predelay.to_bits() {
            run.want = tap_of(predelay, run.sample_rate);
            run.want_for = predelay.to_bits();
        }
        let want = run.want;
        run.size_moved |= size_moved;
        run.segment_left -= 1;
        let fs = f64::from(run.sample_rate);
        let mut loud = false;

        // 1. Predelay: read, then write; a tap change crossfades once no fade runs.
        if !run.fade.is_active() && run.tap != want {
            run.tap_old = run.tap;
            run.tap = want;
            run.fade.start();
        }
        let x = [xl, xr];
        let mut pre = [0.0f32; 2];
        let (from, to) = run.fade.next();
        let fading = from != 0.0;
        for c in 0..2 {
            let new = run.predelay[c].read_int(run.tap);
            pre[c] = if fading { from * run.predelay[c].read_int(run.tap_old) + to * new } else { new };
            run.predelay[c].write(x[c]);
        }

        // 2. Input cuts.
        if hp_moved {
            run.hp = coefs(&run.cut_shape, g_hp);
        }
        if lp_moved {
            run.lp = coefs(&run.cut_shape, g_lp);
        }
        let mut cut = [0.0f32; 2];
        for c in 0..2 {
            let [hp_state, lp_state] = &mut run.cut;
            let y = tick(&run.cut_shape, &run.hp, &mut hp_state[c], f64::from(pre[c]), true);
            let y = tick(&run.cut_shape, &run.lp, &mut lp_state[c], y, false);
            cut[c] = if y.abs() >= FLUSH || y.is_nan() {
                y as f32
            } else {
                if pre[c] == 0.0 {
                    hp_state[c].clear();
                    lp_state[c].clear();
                }
                0.0
            };
            loud |= !(cut[c].abs() < QUIET);
        }

        // 3. Early reflections: 8 taps per side from their own line, scaled by size.
        let mut early = [0.0f64; 2];
        if run.geo.has_early {
            let gain = if run.segment_left == 0 { run.early_end } else { run.early_gain + run.early_step };
            run.early_gain = gain;
            if gain != 0.0 || run.early_step != 0.0 {
                if run.early_size.to_bits() != size.to_bits() {
                    for c in 0..2 {
                        for (tap, t) in run.early_taps[c].iter_mut().zip(&run.geo.early[c]) {
                            *tap = run.early_line[c].cubic_tap(t * size);
                        }
                    }
                    run.early_size = size;
                }
                for c in 0..2 {
                    let mut sum = 0.0f32;
                    for (at, &g) in run.early_taps[c].iter().zip(&ER_GAINS) {
                        let tap = run.early_line[c].read_tap(at);
                        loud |= !(tap.abs() < QUIET);
                        sum += g * tap;
                    }
                    early[c] = f64::from(sum * gain);
                }
            }
            for c in 0..2 {
                run.early_line[c].write(cut[c]);
            }
        }

        // 4. Diffuser. The blend of two orthonormal maps loses energy (about 2.4 dB a stage at d = 0.7); norm restores it on
        // lag-decorrelated channels, so the wet level does not move with diffusion. Computed once per diffusion value.
        if run.norm_diffusion.to_bits() != diffusion.to_bits() {
            let d = f64::from(diffusion);
            for (norm, rho) in run.norm.iter_mut().zip(&run.geo.stage_rho) {
                let energy = d * d + (1.0 - d) * (1.0 - d) + 2.0 * d * (1.0 - d) * rho;
                *norm = (1.0 / energy.max(1e-6).sqrt()) as f32;
            }
            run.norm_diffusion = diffusion;
        }
        let mut v: [f32; 8] = std::array::from_fn(|k| cut[k % 2] * SIGN_IN[k]);
        for s in 0..run.geo.stages {
            let mut delayed = [0.0f32; 8];
            for k in 0..8 {
                let line = &mut run.diffuser[s * 8 + k];
                delayed[k] = line.read_int(run.geo.diffuser[s][k]);
                line.write(v[k]);
            }
            let mut mixed = delayed;
            hadamard8(&mut mixed);
            let norm = run.norm[s];
            for k in 0..8 {
                mixed[k] = f32::from_bits(mixed[k].to_bits() ^ FLIP[s][k]);
                v[k] = (diffusion * mixed[k] + (1.0 - diffusion) * delayed[k]) * norm;
            }
        }

        // 5. FDN: read (len_i + m_i), absorb, Householder, write u_i + v_i. 6. The output taps the raw read r_i.
        let depth = samples(depth_ms, fs);
        let mut a = [0.0f32; 8];
        let (mut yl, mut yr) = (early[0], early[1]);
        for i in 0..8 {
            let [c, s] = run.osc[i];
            let [rc, rs] = run.rot[i];
            run.osc[i] = [c * rc - s * rs, s * rc + c * rs];
            let d = run.geo.base[i] as f64 * size + depth * s;
            run.reads[i] = d;
            let r = run.lines[i].read_cubic(d);
            loud |= !(r.abs() < QUIET);
            let m = &mut run.memory[i];
            let ab = &run.absorb[i];
            let x = f64::from(r);
            let shelf = ab.b0 * x + ab.b1 * m[0] + ab.b2 * m[1] - ab.a1 * m[2] - ab.a2 * m[3];
            m[1] = m[0];
            m[0] = x;
            m[3] = m[2];
            m[2] = shelf;
            let low = (1.0 - ab.c) * shelf + ab.c * m[4];
            m[4] = low;
            a[i] = low as f32;
            yl += SIGN_L[i] * ab.k * x;
            yr += SIGN_R[i] * ab.k * x;
        }
        householder8(&mut a);
        for i in 0..8 {
            run.lines[i].write(a[i] + v[i]);
        }

        // 6. Width.
        let (yl, yr) = (yl as f32, yr as f32);
        let mid = yl * 0.5 + yr * 0.5;
        let side = (yl * 0.5 - yr * 0.5) * width;
        (mid + side, mid - side, loud)
    }
}

impl Module for Reverb {
    fn prepare(&mut self, config: &ProcessConfig) -> Result<(), DspError> {
        config.check(NAME)?;
        self.config = Some(*config);
        self.run = Some(Run::new(Geometry::new(self.flavor, config.sample_rate), config.sample_rate));
        for s in self.smoothers() {
            s.prepare(config.sample_rate, SMOOTH_MS);
        }
        self.lowcut.prepare(config.sample_rate);
        self.highcut.prepare(config.sample_rate);
        self.reset();
        Ok(())
    }

    fn latency_samples(&self) -> u32 {
        0
    }

    /// Settle table: predelay + the diffuser stage maxima + decay_ms(decay x max(1, low / 100)) + the rings of both cuts.
    fn settle_samples(&self) -> u32 {
        let fs = self.config.map_or(48_000, |c| c.sample_rate);
        let t = |i: usize| f64::from(self.targets[i]);
        let cut = shape(CUT_SLOPE_DB, Alignment::Butterworth);
        let diffuser: f64 = self.flavor.table().stages_ms.iter().sum();
        let ms = t(PREDELAY)
            + diffuser
            + settle::decay_ms(t(DECAY) * (t(LOW_DECAY) / 100.0).max(1.0))
            + settle::ring_ms(&cut, t(LOWCUT), fs)
            + settle::ring_ms(&cut, t(HIGHCUT), fs);
        settle::frames(ms, fs)
    }

    fn reset(&mut self) {
        if let Some(run) = self.run.as_mut() {
            run.clear();
            run.idle = true;
        }
        self.snap_all();
    }

    fn params(&self) -> &'static [ParamInfo] {
        &PARAMS
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if !value.is_finite() || index >= PARAMS.len() {
            return;
        }
        let value = value.clamp(PARAMS[index].min, PARAMS[index].max);
        self.targets[index] = value;
        match index {
            LOWCUT => self.lowcut.set_hz(value),
            HIGHCUT => self.highcut.set_hz(value),
            _ => {
                if let Some(s) = self.smoother(index) {
                    s.set_target(value);
                }
            }
        }
    }

    fn param(&self, index: usize) -> f32 {
        self.targets.get(index).copied().unwrap_or(0.0)
    }

    fn process(&mut self, io: &mut BlockIo<'_>) {
        let Some(run) = self.run.as_ref() else { return };
        if run.idle && !self.all_settled() {
            self.snap_all();
        }
        let frames = match io.right.as_deref() {
            Some(right) => io.left.len().min(right.len()),
            None => io.left.len(),
        };
        let mut right = io.right.as_deref_mut();
        let mut loud = false;
        for n in 0..frames {
            let xl = io.left[n];
            let xr = right.as_deref().map_or(xl, |r| r[n]);
            let hot = !(xl.abs() <= QUIET && xr.abs() <= QUIET);
            let Some(run) = self.run.as_mut() else { return };
            if run.idle {
                if !hot {
                    io.left[n] = 0.0;
                    if let Some(r) = right.as_deref_mut() {
                        r[n] = 0.0;
                    }
                    continue;
                }
                run.idle = false;
            }
            run.quiet = if hot { 0 } else { run.quiet.saturating_add(1) };
            let (yl, yr, monitored) = self.step_sample(xl, xr);
            loud |= monitored;
            io.left[n] = yl;
            if let Some(r) = right.as_deref_mut() {
                r[n] = yr;
            }
        }
        let Some(run) = self.run.as_mut() else { return };
        if !run.idle && !loud && run.quiet >= run.geo.gate_samples {
            run.clear();
            run.idle = true;
            self.snap_all();
        }
    }

    fn load_state(&mut self, state: &ParamMap) -> Result<(), DspError> {
        let values = parse_state(NAME, &PARAMS, state)?;
        for (index, value) in values.iter().enumerate() {
            let Some(value) = *value else { continue };
            let value = value.clamp(PARAMS[index].min, PARAMS[index].max);
            self.targets[index] = value;
            match index {
                LOWCUT => self.lowcut.snap(value),
                HIGHCUT => self.highcut.snap(value),
                _ => {
                    if let Some(s) = self.smoother(index) {
                        s.snap(value);
                    }
                }
            }
        }
        self.snap_all();
        Ok(())
    }

    fn flavors(&self) -> &'static [&'static str] {
        &FLAVORS
    }

    fn wet_only(&self) -> bool {
        true
    }

    /// early_db above -60 runs the early reflections every sample, every flavor (DSP-IPC 9.1 rule 3d; the plate has no taps,
    /// so its probe finds no rise and the write ends as a real-time command).
    fn param_work_floor(&self, index: usize) -> Option<f32> {
        (index == EARLY).then_some(EARLY_OFF_DB)
    }

    fn set_flavor(&mut self, flavor: Option<&str>) -> Result<(), DspError> {
        Reverb::set_flavor(self, flavor)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    /// Copies every line (predelay, early, diffuser, FDN) with its position, the input-cut and absorption filter memory, the
    /// tail gate and the modulation oscillators (with the segment position they renormalise on). False, nothing changed, when
    /// from is another type or flavor or sample rate, when from's nominal lengths differ from self's targets (size), when either
    /// runs a predelay tap fade or a size move, or when an input-cut corner of from is still moving.
    fn adopt_state(&mut self, from: &dyn Module) -> bool {
        let Some(from) = from.as_any().and_then(|any| any.downcast_ref::<Reverb>()) else { return false };
        let size_target = self.size_target();
        if from.flavor != self.flavor
            || from.size != size_target
            || from.is_size_moving()
            || self.is_size_moving()
            || from.is_tap_fading()
            || self.is_tap_fading()
            || !from.lowcut.is_settled()
            || !from.highcut.is_settled()
        {
            return false;
        }
        let (Some(run), Some(source)) = (self.run.as_mut(), from.run.as_ref()) else { return false };
        if !run.same_sizes(source) {
            return false;
        }
        for (mine, theirs) in run.predelay.iter_mut().zip(&source.predelay) {
            mine.copy_from(theirs);
        }
        for (mine, theirs) in run.early_line.iter_mut().zip(&source.early_line) {
            mine.copy_from(theirs);
        }
        for (mine, theirs) in run.diffuser.iter_mut().zip(&source.diffuser) {
            mine.copy_from(theirs);
        }
        for (mine, theirs) in run.lines.iter_mut().zip(&source.lines) {
            mine.copy_from(theirs);
        }
        run.cut = source.cut;
        run.memory = source.memory;
        run.osc = source.osc;
        run.segment_left = source.segment_left;
        run.idle = source.idle;
        run.quiet = source.quiet;
        run.reads = source.reads;
        true
    }

    fn param_meta(&self, index: usize) -> ParamMeta {
        let tone = |label, unit| ParamMeta { group: "Tone", ..ParamMeta::new(label, unit, Scale::Log, 0) };
        match index {
            DECAY => ParamMeta::new("Decay", Unit::Ms, Scale::Log, 0),
            PREDELAY => ParamMeta::new("Predelay", Unit::Ms, Scale::Linear, 1),
            SIZE => ParamMeta::new("Size", Unit::Pct, Scale::Linear, 0),
            LOW_DECAY => tone("Low decay", Unit::Pct),
            LOW_XOVER => tone("Low crossover", Unit::Hz),
            DAMPING => tone("Damping", Unit::Hz),
            DIFFUSION => ParamMeta::new("Diffusion", Unit::Pct, Scale::Linear, 0),
            MOD_DEPTH => ParamMeta { group: "Modulation", ..ParamMeta::new("Mod depth", Unit::Ms, Scale::Linear, 2) },
            MOD_RATE => ParamMeta { group: "Modulation", ..ParamMeta::new("Mod rate", Unit::Hz, Scale::Log, 2) },
            EARLY => ParamMeta { labels: &EARLY_LABELS, ..ParamMeta::new("Early level", Unit::Db, Scale::Linear, 1) },
            LOWCUT => tone("Low cut", Unit::Hz),
            HIGHCUT => tone("High cut", Unit::Hz),
            _ => ParamMeta { group: "Stereo", ..ParamMeta::new("Width", Unit::Pct, Scale::Linear, 0) },
        }
    }

    fn label(&self) -> &'static str {
        "Reverb"
    }

    fn category(&self) -> &'static str {
        "reverb"
    }

    /// "Input filter": the low cut (high-pass) plus the high cut (low-pass) at their targets. "Decay": mid_ms, low_ms and
    /// damping_ms (where the T60 is half).
    fn curves(&self, sample_rate: u32, _channels: usize, points: usize) -> Vec<Curve> {
        let (freq_hz, _) = curve_axes(sample_rate, points);
        let cut = shape(CUT_SLOPE_DB, Alignment::Butterworth);
        let g_hp = prewarp(f64::from(self.targets[LOWCUT]), sample_rate);
        let g_lp = prewarp(f64::from(self.targets[HIGHCUT]), sample_rate);
        let response = response_curve("Input filter", &freq_hz, |f| {
            magnitude_db(&cut, g_hp, f, sample_rate, true) + magnitude_db(&cut, g_lp, f, sample_rate, false)
        });
        let decay = f64::from(self.targets[DECAY]);
        let values = BTreeMap::from([
            ("mid_ms".to_string(), decay),
            ("low_ms".to_string(), decay * f64::from(self.targets[LOW_DECAY]) / 100.0),
            ("damping_ms".to_string(), decay / 2.0),
        ]);
        vec![response, Curve::Marks { label: "Decay".to_string(), values }]
    }
}
