//! A mono fractional delay line (dsp/CONTRACT.md, FX targets: interp.rs). Catmull-Rom interpolation is textbook.
//!
//! Every user, per sample: read, then write. After write(x(n - 1)) and before write(x(n)), read_int(d) = x(n - d), so a read
//! of d gives the input d samples ago (a delay of exactly d).

#[derive(Clone, Debug)]
pub struct FracLine {
    buffer: Vec<f32>,
    /// Where the next write goes; the newest sample sits just before it.
    pos: usize,
}

impl FracLine {
    /// Allocates. Control thread only. Panics when capacity < 4 (a caller bug).
    pub fn new(capacity: usize) -> Self {
        assert!(capacity >= 4, "FracLine capacity {capacity} is below 4");
        Self { buffer: vec![0.0; capacity], pos: 0 }
    }

    /// The largest whole delay read_int accepts.
    pub fn capacity(&self) -> usize {
        self.buffer.len()
    }

    /// Audio-safe. Writes the newest sample.
    #[inline]
    pub fn write(&mut self, x: f32) {
        self.buffer[self.pos] = x;
        self.pos += 1;
        if self.pos == self.buffer.len() {
            self.pos = 0;
        }
    }

    /// Audio-safe. The sample written d writes ago counting the last write as 1; d clamped to 1..=capacity.
    #[inline(always)]
    pub fn read_int(&self, d: usize) -> f32 {
        self.buffer[self.index_of(d.clamp(1, self.buffer.len()))]
    }

    /// The buffer index of read_int(d) for d in 1..=capacity.
    #[inline(always)]
    fn index_of(&self, d: usize) -> usize {
        let cap = self.buffer.len();
        // pos < cap and 1 <= d <= cap, so pos + cap - d is in 0..2 cap - 1.
        let index = self.pos + cap - d;
        if index >= cap { index - cap } else { index }
    }

    /// The index of the sample one write older than the one at index.
    #[inline(always)]
    fn older(&self, index: usize) -> usize {
        if index == 0 { self.buffer.len() - 1 } else { index - 1 }
    }

    /// Audio-safe. Catmull-Rom between the samples at floor(d) and floor(d) + 1, weights at t = d - floor(d) over the samples
    /// at floor - 1 .. floor + 2. d clamped to 2.0..=capacity - 2; a non-finite d reads at 2.0; a whole d returns
    /// read_int(d) bit-exact.
    #[inline(always)]
    pub fn read_cubic(&self, d: f64) -> f32 {
        let top = (self.buffer.len() - 2) as f64;
        let d = if d.is_finite() { d.clamp(2.0, top) } else { 2.0 };
        // d is in 2.0..=top, so the cast truncates to floor(d) exactly, without the floor libm call the x86-64 baseline
        // makes (revision 15c perf pass).
        let i = d as usize;
        let whole = i as f64;
        if d == whole {
            return self.read_int(i);
        }
        let [wm1, w0, w1, w2] = cubic_weights((d - whole) as f32);
        self.cubic_sum(i, [wm1, w0, w1, w2])
    }

    /// wm1 x(i - 1) + w0 x(i) + w1 x(i + 1) + w2 x(i + 2), the samples as read_int reads them; 2 <= i <= capacity - 2.
    #[inline(always)]
    fn cubic_sum(&self, i: usize, [wm1, w0, w1, w2]: [f32; 4]) -> f32 {
        let a = self.index_of(i - 1);
        // The four samples sit at a - 3 ..= a unless they wrap (3 of capacity positions): one slice, one bounds check.
        if a >= 3 {
            let s = &self.buffer[a - 3..=a];
            return wm1 * s[3] + w0 * s[2] + w1 * s[1] + w2 * s[0];
        }
        let b = self.older(a);
        let c = self.older(b);
        let e = self.older(c);
        wm1 * self.buffer[a] + w0 * self.buffer[b] + w1 * self.buffer[c] + w2 * self.buffer[e]
    }

    /// Control or audio side (no libm). read_cubic(d) split in two for a d that holds still: the tap once, then
    /// read_tap(tap) per sample, bit-exact equal to read_cubic(d) on the same line contents (revision 15c).
    pub fn cubic_tap(&self, d: f64) -> CubicTap {
        let top = (self.buffer.len() - 2) as f64;
        let d = if d.is_finite() { d.clamp(2.0, top) } else { 2.0 };
        // d is in 2.0..=top, so the cast truncates to floor(d) exactly, without the floor libm call the x86-64 baseline
        // makes (revision 15c perf pass).
        let i = d as usize;
        let whole = i as f64;
        if d == whole {
            return CubicTap { i, weights: [0.0; 4], whole: true };
        }
        CubicTap { i, weights: cubic_weights((d - whole) as f32), whole: false }
    }

    /// Audio-safe. read_cubic(d) for the tap cubic_tap(d) of a line of the same capacity.
    #[inline(always)]
    pub fn read_tap(&self, tap: &CubicTap) -> f32 {
        if tap.whole { self.read_int(tap.i) } else { self.cubic_sum(tap.i, tap.weights) }
    }

    /// Audio-safe. Zeros and the start position, as after new.
    pub fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.pos = 0;
    }

    /// Audio-safe. False (nothing changed) when the capacities differ; else the contents and position are copied, so both
    /// lines continue identically.
    pub fn copy_from(&mut self, from: &FracLine) -> bool {
        if self.buffer.len() != from.buffer.len() {
            return false;
        }
        self.buffer.copy_from_slice(&from.buffer);
        self.pos = from.pos;
        true
    }
}

/// A fixed fractional read (FracLine::cubic_tap): the whole part and the Catmull-Rom weights.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CubicTap {
    i: usize,
    weights: [f32; 4],
    whole: bool,
}

/// The Catmull-Rom weights at t over the samples at floor - 1 .. floor + 2.
#[inline(always)]
fn cubic_weights(t: f32) -> [f32; 4] {
    [
        t * ((2.0 - t) * t - 1.0) * 0.5,
        (t * t * (3.0 * t - 5.0) + 2.0) * 0.5,
        t * ((4.0 - 3.0 * t) * t + 1.0) * 0.5,
        t * t * (t - 1.0) * 0.5,
    ]
}
