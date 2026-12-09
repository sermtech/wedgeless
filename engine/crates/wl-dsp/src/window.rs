//! A sliding minimum or maximum over the last len samples, shared by the gate's detector and the limiter's hold
//! (dsp/CONTRACT.md, Shared DSP helpers).

/// Audio-safe after `new`. The maximum (MAX true) or minimum (MAX false) of the last `len` values: a ring of
/// (value, sample index) entries in monotonic order, so each sample costs amortized O(1) and never more than the
/// ring's capacity.
pub struct SlidingWindow<const MAX: bool> {
    values: Vec<f32>,
    stamps: Vec<u64>,
    head: usize,
    count: usize,
    now: u64,
}

/// The maximum of the last N values.
pub type SlidingMax = SlidingWindow<true>;
/// The minimum of the last N values.
pub type SlidingMin = SlidingWindow<false>;

impl<const MAX: bool> SlidingWindow<MAX> {
    /// Control thread: allocates. A capacity of 0 counts as 1. The window length is the capacity.
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self { values: vec![0.0; capacity], stamps: vec![0; capacity], head: 0, count: 0, now: 0 }
    }

    pub fn capacity(&self) -> usize {
        self.values.len()
    }

    pub fn reset(&mut self) {
        self.head = 0;
        self.count = 0;
        self.now = 0;
    }

    /// Audio-safe. False (nothing changed) when the capacity differs; else every held entry, its stamp and the clock
    /// are copied, so both windows continue identically.
    pub fn copy_from(&mut self, from: &Self) -> bool {
        if self.values.len() != from.values.len() {
            return false;
        }
        self.values.copy_from_slice(&from.values);
        self.stamps.copy_from_slice(&from.stamps);
        self.head = from.head;
        self.count = from.count;
        self.now = from.now;
        true
    }

    /// Adds one value and returns the extreme of the window that ends with it.
    #[inline]
    pub fn push(&mut self, value: f32) -> f32 {
        let capacity = self.values.len();
        let len = capacity as u64;
        while self.count > 0 && self.stamps[self.head] + len <= self.now {
            self.head = (self.head + 1) % capacity;
            self.count -= 1;
        }
        while self.count > 0 {
            let back = self.values[(self.head + self.count - 1) % capacity];
            let keeps = if MAX { back > value } else { back < value };
            if keeps {
                break;
            }
            self.count -= 1;
        }
        let slot = (self.head + self.count) % capacity;
        self.values[slot] = value;
        self.stamps[slot] = self.now;
        self.count += 1;
        self.now += 1;
        self.values[self.head]
    }
}
