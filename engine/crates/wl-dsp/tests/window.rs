//! The sliding window through the public API (dsp/CONTRACT.md, Shared DSP helpers, window.rs).
use wl_dsp::window::{SlidingMax, SlidingMin};

mod common;
use common::heap_ops_during;

fn values(seed: u64, n: usize) -> Vec<f32> {
    let mut s = seed;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 40) as f32 / (1u64 << 24) as f32
        })
        .collect()
}

/// The max (or min) of the last len values pushed up to and including index i.
fn brute(xs: &[f32], i: usize, len: usize, max: bool) -> f32 {
    let window = &xs[(i + 1).saturating_sub(len)..=i];
    if max { window.iter().copied().fold(f32::MIN, f32::max) } else { window.iter().copied().fold(f32::MAX, f32::min) }
}

#[test]
fn sliding_max_and_min_match_brute_force_for_several_lengths() {
    let xs = values(1, 100_000);
    for len in [1usize, 7, 1200] {
        let mut hi = SlidingMax::new(len);
        let mut lo = SlidingMin::new(len);
        assert_eq!(hi.capacity(), len);
        for (i, &x) in xs.iter().enumerate() {
            assert_eq!(hi.push(x), brute(&xs, i, len, true), "max, len {len}, sample {i}");
            assert_eq!(lo.push(x), brute(&xs, i, len, false), "min, len {len}, sample {i}");
        }
    }
    assert_eq!(SlidingMax::new(0).capacity(), 1, "a capacity of 0 counts as 1");
}

#[test]
fn length_one_is_identity() {
    let xs = values(4, 10_000);
    let mut hi = SlidingMax::new(1);
    let mut lo = SlidingMin::new(1);
    for &x in &xs {
        assert_eq!(hi.push(x), x);
        assert_eq!(lo.push(x), x);
    }
}

#[test]
fn push_never_allocates() {
    let xs = values(5, 50_000);
    let mut hi = SlidingMax::new(1200);
    let mut lo = SlidingMin::new(1200);
    let ops = heap_ops_during(|| {
        for (i, &x) in xs.iter().enumerate() {
            if i == 30_000 {
                hi.reset();
                lo.reset();
            }
            hi.push(x);
            lo.push(x);
        }
    });
    assert_eq!(ops, 0);
}
