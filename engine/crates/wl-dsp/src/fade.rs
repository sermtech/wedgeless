//! A one-shot crossfade of two correlated paths (dsp/CONTRACT.md, Primitives).

use crate::smooth::GAIN_SEGMENT;
use std::f64::consts::FRAC_PI_2;

/// Samples between cos^2 conversions; the gain moves linearly in between.
const SEGMENT: u32 = GAIN_SEGMENT as u32;

#[derive(Clone, Debug)]
pub struct Crossfade {
    frames: u32,
    done: u32,
    active: bool,
    /// The running segment: where it starts and ends, and its per-sample step.
    start_gain: f32,
    end_gain: f32,
    step: f32,
}

/// The from-gain at a position: cos^2, and exactly 0.0 from the last frame on.
fn from_gain(position: u32, frames: u32) -> f32 {
    if position >= frames {
        return 0.0;
    }
    let angle = position as f64 / frames as f64 * FRAC_PI_2;
    angle.cos().powi(2) as f32
}

impl Crossfade {
    /// `frames` of 0 finishes at once.
    pub fn new(frames: u32) -> Self {
        Self { frames, done: 0, active: false, start_gain: 1.0, end_gain: 1.0, step: 0.0 }
    }

    pub fn start(&mut self) {
        self.done = 0;
        self.active = self.frames > 0;
        self.start_gain = 1.0;
        self.end_gain = 1.0;
        self.step = 0.0;
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// (from_gain, to_gain): cos^2 and sin^2 of the position, converted once per SEGMENT and linear in
    /// between, summing to 1.0. Inactive gives (0.0, 1.0). The last active sample is exactly (0.0, 1.0).
    pub fn next(&mut self) -> (f32, f32) {
        if !self.active {
            return (0.0, 1.0);
        }
        let offset = self.done % SEGMENT;
        if offset == 0 {
            let length = SEGMENT.min(self.frames - self.done);
            self.start_gain = self.end_gain;
            self.end_gain = from_gain(self.done.saturating_add(length), self.frames);
            self.step = (self.end_gain - self.start_gain) / length as f32;
        }
        self.done += 1;
        if self.done >= self.frames {
            self.active = false;
            return (0.0, 1.0);
        }
        let from = (self.start_gain + self.step * (offset + 1) as f32).max(self.end_gain);
        (from, 1.0 - from)
    }
}
