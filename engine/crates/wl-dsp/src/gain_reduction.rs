//! The ways a dynamics module moves its gain, so key loss behaves the same everywhere (dsp/CONTRACT.md).
use crate::fastmath::{db_to_gain, gain_to_db};

/// Below this many dB of reduction the helper snaps to exactly 0 dB.
const SNAP_DB: f32 = 0.001;
const DEFAULT_ATTACK_MS: f32 = 10.0;
const DEFAULT_RELEASE_MS: f32 = 100.0;

/// One-pole attack and release in dB, converted to gain on every sample with fastmath, so there is no segment lag.
/// With an open slew set, less reduction moves instead as a linear-gain slew whose step is read every sample.
pub struct GainReduction {
    sample_rate: u32,
    attack_ms: f32,
    release_ms: f32,
    attack_coef: f64,
    release_coef: f64,
    /// The one-pole state. Kept in f64: a slow one-pole step toward a large reduction is below f32 resolution and
    /// would stall short. Stale while the slew moves the gain; the one-pole reloads it from the current gain.
    reduction_db: f64,
    stale: bool,
    gain: f32,
    /// The open slew's ms and its per-sample step, 1 / N.
    open_ramp_ms: Option<f32>,
    open_step: f64,
    /// The slew's gain in f64, so N equal steps add up to the whole move at any N; valid while `slewing`.
    slew_gain: f64,
    slewing: bool,
}

/// Per-sample smoothing coefficient: 1 - exp(-1 / time constant in samples); 1 (at once) for no time.
pub(crate) fn coefficient(sample_rate: u32, ms: f32) -> f64 {
    let samples = f64::from(sample_rate) * f64::from(ms) / 1000.0;
    if samples < 1.0 { 1.0 } else { 1.0 - (-1.0 / samples).exp() }
}

/// A time that is finite and 0 or more, else the current one.
fn time_or(ms: f32, current: f32) -> f32 {
    if ms.is_finite() && ms >= 0.0 { ms } else { current }
}

/// The wanted reduction in f64: 0 when the key is lost or the value is not finite or is negative.
#[inline]
fn wanted_db(db: f32, key_lost: bool) -> f64 {
    if key_lost || !db.is_finite() || db < 0.0 { 0.0 } else { f64::from(db) }
}

/// 1 / N with N = max(1, round(ms * sample_rate / 1000)), rounded without libm.
fn slew_step(sample_rate: u32, ms: f32) -> f64 {
    let samples = ((f64::from(ms) * f64::from(sample_rate) / 1000.0 + 0.5) as u32).max(1);
    1.0 / f64::from(samples)
}

impl GainReduction {
    /// 48 kHz, 10 ms attack, 100 ms release, no open slew until `prepare`, `set_times` and `set_open_ramp` say otherwise.
    pub fn new() -> Self {
        let mut reducer = Self {
            sample_rate: 48_000,
            attack_ms: DEFAULT_ATTACK_MS,
            release_ms: DEFAULT_RELEASE_MS,
            attack_coef: 1.0,
            release_coef: 1.0,
            reduction_db: 0.0,
            stale: false,
            gain: 1.0,
            open_ramp_ms: None,
            open_step: 1.0,
            slew_gain: 1.0,
            slewing: false,
        };
        reducer.update_coefficients();
        reducer
    }

    fn update_coefficients(&mut self) {
        self.attack_coef = coefficient(self.sample_rate, self.attack_ms);
        self.release_coef = coefficient(self.sample_rate, self.release_ms);
        if let Some(ms) = self.open_ramp_ms {
            self.open_step = slew_step(self.sample_rate, ms);
        }
    }

    /// Control thread. A rate of 0 makes every move at once.
    pub fn prepare(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate;
        self.update_coefficients();
    }

    /// A time that is not finite or is negative is ignored; 0 moves at once.
    pub fn set_times(&mut self, attack_ms: f32, release_ms: f32) {
        self.attack_ms = time_or(attack_ms, self.attack_ms);
        self.release_ms = time_or(release_ms, self.release_ms);
        self.update_coefficients();
    }

    /// Audio-safe, no libm. None: less reduction follows the one-pole release. Some(ms): less reduction moves as a
    /// linear-gain slew of 1 / max(1, round(ms * sample_rate / 1000)) per sample. The step is read every sample, so a
    /// changed ms applies from the next sample, also in the middle of an opening. Some with a non-finite or negative
    /// ms is ignored.
    pub fn set_open_ramp(&mut self, ms: Option<f32>) {
        match ms {
            None => self.open_ramp_ms = None,
            Some(ms) if ms.is_finite() && ms >= 0.0 => {
                self.open_ramp_ms = Some(ms);
                self.open_step = slew_step(self.sample_rate, ms);
            }
            Some(_) => {}
        }
    }

    /// Audio-safe. Returns the linear gain for this sample.
    pub fn next(&mut self, wanted_reduction_db: f32, key_lost: bool) -> f32 {
        let wanted = wanted_db(wanted_reduction_db, key_lost);
        if self.open_ramp_ms.is_some() {
            let wanted_gain = db_to_gain(-(wanted as f32));
            if wanted_gain >= self.gain {
                // Slew: up by exactly min(1 / N, wanted gain - gain), from the current gain.
                if !self.slewing {
                    self.slew_gain = f64::from(self.gain);
                    self.slewing = true;
                }
                if f64::from(wanted_gain) - self.slew_gain <= self.open_step {
                    self.slew_gain = f64::from(wanted_gain);
                    self.gain = wanted_gain;
                } else {
                    self.slew_gain += self.open_step;
                    self.gain = self.slew_gain as f32;
                }
                self.stale = true;
                return self.gain;
            }
        }
        self.slewing = false;
        if self.stale {
            self.reduction_db = f64::from(-gain_to_db(self.gain));
            self.stale = false;
        }
        let coef = if wanted > self.reduction_db { self.attack_coef } else { self.release_coef };
        self.reduction_db += (wanted - self.reduction_db) * coef;
        self.gain = db_to_gain(-(self.reduction_db as f32)).min(1.0);
        // Snap on what reduction_db() reports, so a reported value is either 0 or at least SNAP_DB.
        if wanted == 0.0 && self.reduction_db < f64::from(2.0 * SNAP_DB) && -gain_to_db(self.gain) < SNAP_DB {
            self.reduction_db = 0.0;
            self.gain = 1.0;
        }
        self.gain
    }

    /// The reduction of the current gain: -gain_to_db(gain).
    pub fn reduction_db(&self) -> f32 {
        0.0 - gain_to_db(self.gain)
    }

    /// Audio-safe. Settles at `reduction_db` (clamped at 0; a non-finite value counts as 0) with no movement running;
    /// the times and the open slew setting stay.
    pub fn reset_to(&mut self, reduction_db: f32) {
        let db = if reduction_db.is_finite() { reduction_db.max(0.0) } else { 0.0 };
        self.reduction_db = f64::from(db);
        self.gain = db_to_gain(-db).min(1.0);
        self.stale = false;
        self.slewing = false;
        self.slew_gain = f64::from(self.gain);
    }

    /// Audio-safe. Back to no reduction at once: reset_to(0).
    pub fn reset(&mut self) {
        self.reset_to(0.0);
    }

    /// Audio-safe. The current gain and reduction (with the slew's position, so an opening continues); the times, the
    /// slew step and the open-ramp setting stay self's.
    pub fn copy_state_from(&mut self, from: &GainReduction) {
        self.reduction_db = from.reduction_db;
        self.stale = from.stale;
        self.gain = from.gain;
        self.slew_gain = from.slew_gain;
        self.slewing = from.slewing;
    }
}

impl Default for GainReduction {
    fn default() -> Self {
        Self::new()
    }
}

pub const SLOW_ATTACK_MS: f32 = 150.0;
pub const SLOW_RELEASE_FACTOR: f32 = 5.0;
pub const SLOW_RELEASE_MAX_MS: f32 = 5000.0;

/// Program-dependent release in dB (dsp/CONTRACT.md, DualRelease): a slow stage s follows sustained reduction and
/// releases slowly; a fast stage f carries the transient part above it and releases at the set release time.
pub struct DualRelease {
    sample_rate: u32,
    attack_ms: f32,
    release_ms: f32,
    attack_coef: f64,
    fast_release_coef: f64,
    slow_attack_coef: f64,
    slow_release_coef: f64,
    slow: f64,
    fast: f64,
    gain: f32,
}

impl DualRelease {
    /// 48 kHz, 10 ms attack, 100 ms release until `prepare` and `set_times` say otherwise.
    pub fn new() -> Self {
        let mut reducer = Self {
            sample_rate: 48_000,
            attack_ms: DEFAULT_ATTACK_MS,
            release_ms: DEFAULT_RELEASE_MS,
            attack_coef: 1.0,
            fast_release_coef: 1.0,
            slow_attack_coef: 1.0,
            slow_release_coef: 1.0,
            slow: 0.0,
            fast: 0.0,
            gain: 1.0,
        };
        reducer.update_coefficients();
        reducer
    }

    fn update_coefficients(&mut self) {
        let slow_release_ms = (SLOW_RELEASE_FACTOR * self.release_ms).min(SLOW_RELEASE_MAX_MS);
        self.attack_coef = coefficient(self.sample_rate, self.attack_ms);
        self.fast_release_coef = coefficient(self.sample_rate, self.release_ms);
        self.slow_attack_coef = coefficient(self.sample_rate, SLOW_ATTACK_MS);
        self.slow_release_coef = coefficient(self.sample_rate, slow_release_ms);
    }

    /// Control thread.
    pub fn prepare(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate;
        self.update_coefficients();
    }

    /// Audio-safe, but libm (exp): call it when a time changes. attack_ms 0 is instant; a time that is not finite or
    /// is negative is ignored.
    pub fn set_times(&mut self, attack_ms: f32, release_ms: f32) {
        self.attack_ms = time_or(attack_ms, self.attack_ms);
        self.release_ms = time_or(release_ms, self.release_ms);
        self.update_coefficients();
    }

    /// Audio-safe. The linear gain for this sample, at most 1.0. With key_lost both stages release at the release
    /// time, so the reduction eases to exactly 1.0 and never steps.
    pub fn next(&mut self, wanted_reduction_db: f32, key_lost: bool) -> f32 {
        let wanted = wanted_db(wanted_reduction_db, key_lost);
        let slow_release = if key_lost { self.fast_release_coef } else { self.slow_release_coef };
        let before = self.slow;
        self.slow += (if wanted > self.slow { self.slow_attack_coef } else { slow_release }) * (wanted - self.slow);
        // What the slow stage took over leaves the fast stage at once, so s + f never grows past a steady wanted.
        self.fast = (self.fast - (self.slow - before).max(0.0)).max(0.0);
        let transient = (wanted - self.slow).max(0.0);
        self.fast += (if transient > self.fast { self.attack_coef } else { self.fast_release_coef }) * (transient - self.fast);
        if wanted == 0.0 && self.slow + self.fast < f64::from(SNAP_DB) {
            self.slow = 0.0;
            self.fast = 0.0;
            self.gain = 1.0;
        } else {
            self.gain = db_to_gain(-((self.slow + self.fast) as f32)).min(1.0);
        }
        self.gain
    }

    /// The reduction in dB, s + f.
    pub fn reduction_db(&self) -> f32 {
        (self.slow + self.fast) as f32
    }

    /// Audio-safe. s = 0 and f = the value (clamped at 0; a non-finite value counts as 0), with nothing moving.
    pub fn reset_to(&mut self, reduction_db: f32) {
        let db = if reduction_db.is_finite() { reduction_db.max(0.0) } else { 0.0 };
        self.slow = 0.0;
        self.fast = f64::from(db);
        self.gain = db_to_gain(-db).min(1.0);
    }

    /// Audio-safe. reset_to(0).
    pub fn reset(&mut self) {
        self.reset_to(0.0);
    }

    /// Audio-safe. s and f (and the gain they give); the times stay self's.
    pub fn copy_state_from(&mut self, from: &DualRelease) {
        self.slow = from.slow;
        self.fast = from.fast;
        self.gain = from.gain;
    }
}

impl Default for DualRelease {
    fn default() -> Self {
        Self::new()
    }
}
