//! A mono sample-exact delay line (dsp/CONTRACT.md, Primitives).

#[derive(Clone, Debug)]
pub struct DelayLine {
    buffer: Vec<f32>,
    write: usize,
    delay: usize,
    max_delay: usize,
}

impl DelayLine {
    /// Allocates. Control thread only.
    pub fn new(max_delay: usize) -> Self {
        Self { buffer: vec![0.0; max_delay + 1], write: 0, delay: 0, max_delay }
    }

    /// Allocates. Control thread only. A line whose delay is fixed at `samples`.
    pub fn fixed(samples: usize) -> Self {
        let mut line = Self::new(samples);
        line.set_delay(samples);
        line
    }

    pub fn set_delay(&mut self, samples: usize) {
        self.delay = samples.min(self.max_delay);
    }

    pub fn delay(&self) -> usize {
        self.delay
    }

    pub fn max_delay(&self) -> usize {
        self.max_delay
    }

    /// In place. The line keeps its history across calls, so block sizes do not matter.
    pub fn process(&mut self, audio: &mut [f32]) {
        let len = self.buffer.len();
        for sample in audio.iter_mut() {
            self.buffer[self.write] = *sample;
            let read = (self.write + len - self.delay) % len;
            *sample = self.buffer[read];
            self.write = (self.write + 1) % len;
        }
    }

    pub fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.write = 0;
    }

    /// Audio-safe. False (nothing changed) when max_delay or delay differ; else the line's contents and position are
    /// copied, so both lines continue identically.
    pub fn copy_from(&mut self, from: &DelayLine) -> bool {
        if self.max_delay != from.max_delay || self.delay != from.delay {
            return false;
        }
        self.buffer.copy_from_slice(&from.buffer);
        self.write = from.write;
        true
    }
}
