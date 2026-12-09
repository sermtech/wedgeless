//! A gain that moves in a straight line to its target, one frame at a time: the pad's and the cues' levels and fades.
//! Plain numbers, so it is safe on the audio thread.

#[derive(Clone, Copy)]
pub(crate) struct Ramp {
    pub value: f32,
    pub target: f32,
    step: f32,
    /// Frames until `value` is `target`.
    pub left: u32,
}

impl Ramp {
    /// At rest at `value`.
    pub(crate) const fn at(value: f32) -> Ramp {
        Ramp { value, target: value, step: 0.0, left: 0 }
    }

    /// Moves one frame along and gives the value there; the last frame lands on the target exactly.
    #[inline]
    pub(crate) fn tick(&mut self) -> f32 {
        if self.left > 0 {
            self.value = if self.left == 1 { self.target } else { self.value + self.step };
            self.left -= 1;
        }
        self.value
    }

    /// To `target` over `frames` (not 0) from where it is.
    pub(crate) fn set(&mut self, target: f32, frames: u32) {
        self.target = target;
        self.step = (target - self.value) / frames as f32;
        self.left = frames;
    }

    /// To `target` over at least one frame; one that is there already rests at once, and the answer is false.
    pub(crate) fn ramp_to(&mut self, target: f32, frames: u32) -> bool {
        if (self.value - target).abs() < 1e-6 {
            *self = Ramp { value: target, target, step: self.step, left: 0 };
            return false;
        }
        self.set(target, frames.max(1));
        true
    }
}
