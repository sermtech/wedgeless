//! Click-free parameter ramps (dsp/CONTRACT.md, Primitives).
use crate::model::MIN_LANE_MIX_DB;

const MIN_MULTIPLICATIVE: f32 = 1e-9;

/// dB is converted to gain once per this many samples; the gain moves linearly between (dsp/CONTRACT.md).
pub const GAIN_SEGMENT: usize = 16;

/// Plain dB to linear gain. Not fastmath's: modules that need the exact powf use this.
pub(crate) fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// db_to_gain, but exactly 0 at or below MIN_LANE_MIX_DB (-90 dB): the gain module's floor and a silent lane.
pub(crate) fn gain_or_silence(db: f32) -> f32 {
    if db <= MIN_LANE_MIX_DB { 0.0 } else { db_to_gain(db) }
}

/// Linear for dB and mix; Multiplicative for Hz and linear gain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmoothKind {
    Linear,
    Multiplicative,
}

#[derive(Clone, Debug)]
pub struct Smoother {
    kind: SmoothKind,
    current: f32,
    target: f32,
    /// Added (Linear) or multiplied (Multiplicative) per sample.
    step: f32,
    remaining: u32,
    ramp_samples: u32,
}

impl Smoother {
    /// Starts settled at `value`. Until `prepare` the ramp is 0, so targets apply at once.
    pub fn new(kind: SmoothKind, value: f32) -> Self {
        let value = if value.is_finite() { Self::clamp(kind, value) } else { Self::clamp(kind, 0.0) };
        Self { kind, current: value, target: value, step: 0.0, remaining: 0, ramp_samples: 0 }
    }

    fn clamp(kind: SmoothKind, value: f32) -> f32 {
        match kind {
            SmoothKind::Linear => value,
            SmoothKind::Multiplicative => value.max(MIN_MULTIPLICATIVE),
        }
    }

    /// `ramp_ms` of 0 (or a non-finite or negative value) means a target applies at once.
    pub fn prepare(&mut self, sample_rate: u32, ramp_ms: f32) {
        self.ramp_samples = if ramp_ms.is_finite() && ramp_ms > 0.0 {
            (sample_rate as f64 * ramp_ms as f64 / 1000.0).round() as u32
        } else {
            0
        };
        self.snap(self.target);
    }

    pub fn set_target(&mut self, target: f32) {
        if !target.is_finite() {
            return;
        }
        let target = Self::clamp(self.kind, target);
        if target == self.target {
            return;
        }
        if self.ramp_samples == 0 {
            self.snap(target);
            return;
        }
        self.target = target;
        self.remaining = self.ramp_samples;
        let n = self.ramp_samples as f32;
        self.step = match self.kind {
            SmoothKind::Linear => (target - self.current) / n,
            SmoothKind::Multiplicative => (target / self.current).powf(1.0 / n),
        };
    }

    pub fn snap(&mut self, value: f32) {
        if !value.is_finite() {
            return;
        }
        let value = Self::clamp(self.kind, value);
        self.current = value;
        self.target = value;
        self.step = 0.0;
        self.remaining = 0;
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    pub fn current(&self) -> f32 {
        self.current
    }

    pub fn is_settled(&self) -> bool {
        self.remaining == 0
    }

    /// One segment on: the value after GAIN_SEGMENT calls of `next`, or the current value when settled.
    pub fn advance_segment(&mut self) -> f32 {
        if self.remaining == 0 {
            return self.current;
        }
        let mut value = self.current;
        for _ in 0..GAIN_SEGMENT {
            value = self.next();
        }
        value
    }

    /// Advances one sample. The last ramp sample is EXACTLY the target; after that it stays there.
    pub fn next(&mut self) -> f32 {
        if self.remaining == 0 {
            return self.current;
        }
        self.remaining -= 1;
        if self.remaining == 0 {
            self.current = self.target;
        } else {
            match self.kind {
                SmoothKind::Linear => self.current += self.step,
                SmoothKind::Multiplicative => self.current *= self.step,
            }
        }
        self.current
    }
}

/// A gain that follows a smoother and converts its value once per GAIN_SEGMENT samples, moving linearly in between.
/// The state lives across blocks, so the cost and the result do not depend on the block size. The smoother runs
/// one segment ahead of the gain.
pub(crate) struct Segments {
    /// The smoother value the current gain was converted from, and that gain.
    at: f32,
    gain: f32,
    /// Samples left in the running segment, its per-sample step, and where it ends.
    left: usize,
    step: f32,
    end_at: f32,
    end_gain: f32,
}

impl Segments {
    pub(crate) fn new(at: f32, convert: fn(f32) -> f32) -> Self {
        Self { at, gain: convert(at), left: 0, step: 0.0, end_at: at, end_gain: 0.0 }
    }

    /// Settled at the smoother's current value, whatever segment was running.
    pub(crate) fn snap(&mut self, smoother: &Smoother, convert: fn(f32) -> f32) {
        *self = Self::new(smoother.current(), convert);
    }

    /// True when no segment runs and the smoother is at rest on the value the gain holds.
    pub(crate) fn is_idle(&self, smoother: &Smoother) -> bool {
        self.left == 0 && smoother.is_settled() && smoother.current() == self.at
    }

    pub(crate) fn next(&mut self, smoother: &mut Smoother, convert: fn(f32) -> f32) -> f32 {
        if self.left == 0 {
            if smoother.current() != self.at {
                self.at = smoother.current();
                self.gain = convert(self.at);
            }
            if smoother.is_settled() {
                return self.gain;
            }
            self.end_at = smoother.advance_segment();
            self.end_gain = convert(self.end_at);
            self.step = (self.end_gain - self.gain) / GAIN_SEGMENT as f32;
            self.left = GAIN_SEGMENT;
        }
        self.left -= 1;
        if self.left == 0 {
            self.gain = self.end_gain;
            self.at = self.end_at;
        } else {
            self.gain += self.step;
        }
        self.gain
    }

    /// The gain of the last sample.
    pub(crate) fn gain(&self) -> f32 {
        self.gain
    }
}
