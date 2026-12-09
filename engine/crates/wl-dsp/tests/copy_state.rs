//! State copies of the shared primitives (dsp/CONTRACT.md, State transfer; CONTRACT-PATCH P16 C1 to C5): after a copy the
//! target continues exactly as the source would, and a refused copy changes nothing.
use wl_dsp::delay::DelayLine;
use wl_dsp::gain_reduction::{DualRelease, GainReduction};
use wl_dsp::keyfilter::KeyFilter;
use wl_dsp::window::SlidingWindow;

mod common;
use common::{SR, heap_ops_during};

fn noise(seed: u64, frames: usize) -> Vec<f32> {
    let mut s = seed;
    (0..frames)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        })
        .collect()
}

fn bits(x: &[f32]) -> Vec<u32> {
    x.iter().map(|s| s.to_bits()).collect()
}

// ---- C1 DelayLine::copy_from ----

fn line(max_delay: usize, delay: usize, history: &[f32]) -> DelayLine {
    let mut l = DelayLine::new(max_delay);
    l.set_delay(delay);
    l.process(&mut history.to_vec());
    l
}

#[test]
fn delay_copy_continues_identically() {
    let a = line(64, 23, &noise(1, 101));
    let mut b = line(64, 23, &noise(2, 37));
    assert!(b.copy_from(&a), "same max_delay and delay: copied");
    let mut a = a;
    let mut x = noise(3, 2 * 64);
    let mut y = x.clone();
    a.process(&mut x);
    b.process(&mut y);
    assert_eq!(bits(&x), bits(&y), "both lines continue identically");
}

#[test]
fn delay_copy_refuses_other_size() {
    let source = line(64, 23, &noise(1, 101));
    for (max_delay, delay) in [(32, 23), (64, 10)] {
        let mut target = line(max_delay, delay, &noise(2, 37));
        let mut untouched = target.clone();
        assert!(!target.copy_from(&source), "max_delay {max_delay}, delay {delay}: refused");
        let mut x = noise(3, 2 * 64);
        let mut y = x.clone();
        target.process(&mut x);
        untouched.process(&mut y);
        assert_eq!(bits(&x), bits(&y), "max_delay {max_delay}, delay {delay}: target unchanged");
    }
}

// ---- C2 SlidingWindow::copy_from ----

fn window<const MAX: bool>(capacity: usize, history: &[f32]) -> SlidingWindow<MAX> {
    let mut w = SlidingWindow::<MAX>::new(capacity);
    for &v in history {
        w.push(v);
    }
    w
}

/// 3 x capacity pushes of the same values on both.
fn same_pushes<const MAX: bool>(a: &mut SlidingWindow<MAX>, b: &mut SlidingWindow<MAX>, capacity: usize) {
    for (i, v) in noise(9, 3 * capacity).into_iter().enumerate() {
        assert_eq!(a.push(v).to_bits(), b.push(v).to_bits(), "push {i}");
    }
}

fn window_copy_case<const MAX: bool>() {
    let a = window::<MAX>(32, &noise(1, 50));
    let mut b = window::<MAX>(32, &noise(2, 7));
    assert!(b.copy_from(&a), "same capacity: copied");
    let mut a = a;
    same_pushes(&mut a, &mut b, 32);
}

#[test]
fn window_copy_continues_identically() {
    window_copy_case::<true>();
    window_copy_case::<false>();
}

fn window_refuse_case<const MAX: bool>() {
    let source = window::<MAX>(16, &noise(1, 50));
    let mut target = window::<MAX>(32, &noise(2, 40));
    let mut twin = window::<MAX>(32, &noise(2, 40));
    assert!(!target.copy_from(&source), "other capacity: refused");
    same_pushes(&mut target, &mut twin, 32);
}

#[test]
fn window_copy_refuses_other_capacity() {
    window_refuse_case::<true>();
    window_refuse_case::<false>();
}

// ---- C3 KeyFilter::copy_state_from ----

fn filter(params: &[(usize, f32)]) -> KeyFilter {
    let mut k = KeyFilter::new();
    k.prepare(SR);
    for &(index, value) in params {
        k.load_param(index, value);
    }
    k
}

/// Both channels of the key filter over two signals, interleaved as [left, right] per sample.
fn run_key(k: &mut KeyFilter, left: &[f32], right: &[f32]) -> Vec<f32> {
    left.iter().zip(right).flat_map(|(&l, &r)| k.next([l, r], 2)).collect()
}

const KEY_CASES: [&[(usize, f32)]; 5] = [
    &[(0, 120.0), (1, 12.0)],
    &[(0, 120.0), (1, 48.0)],
    &[(2, 3000.0), (3, 12.0)],
    &[(2, 3000.0), (3, 48.0)],
    &[(0, 150.0), (1, 48.0), (2, 4000.0), (3, 12.0)],
];

#[test]
fn keyfilter_copy_continues_identically() {
    for params in KEY_CASES {
        let mut a = filter(params);
        run_key(&mut a, &noise(1, 24_000), &noise(2, 24_000));
        let mut b = filter(params);
        run_key(&mut b, &noise(3, 1000), &noise(4, 1000));
        assert!(b.copy_state_from(&a), "{params:?}: copied");
        let (l, r) = (noise(5, SR as usize), noise(6, SR as usize));
        assert_eq!(bits(&run_key(&mut a, &l, &r)), bits(&run_key(&mut b, &l, &r)), "{params:?}: identical for 1 s");
    }
}

/// A copy from source into target is refused, and target then plays exactly as its twin that got no call.
fn assert_key_refused(source: &KeyFilter, target: &mut KeyFilter, twin: &mut KeyFilter, what: &str) {
    assert!(!target.copy_state_from(source), "{what}: refused");
    let (l, r) = (noise(7, 9600), noise(8, 9600));
    assert_eq!(bits(&run_key(target, &l, &r)), bits(&run_key(twin, &l, &r)), "{what}: target unchanged");
}

/// A filter of these params that has run the same history as its twins.
fn ran(params: &[(usize, f32)], seed: u64) -> KeyFilter {
    let mut k = filter(params);
    run_key(&mut k, &noise(seed, 4800), &noise(seed + 1, 4800));
    k
}

#[test]
fn keyfilter_copy_refuses_during_change() {
    let params: &[(usize, f32)] = &[(0, 120.0), (1, 12.0)];
    // The source runs a warm-up, then a fade.
    let mut source = ran(params, 1);
    source.set_param(1, 24.0);
    run_key(&mut source, &noise(3, 10), &noise(4, 10));
    assert_key_refused(&source, &mut ran(&[(0, 120.0), (1, 24.0)], 11), &mut ran(&[(0, 120.0), (1, 24.0)], 11), "source warming up");
    run_key(&mut source, &noise(3, 4800), &noise(4, 4800));
    assert_key_refused(&source, &mut ran(&[(0, 120.0), (1, 24.0)], 11), &mut ran(&[(0, 120.0), (1, 24.0)], 11), "source fading");
    // The target runs a warm-up.
    let source = ran(params, 1);
    let mut target = ran(params, 11);
    let mut twin = ran(params, 11);
    for k in [&mut target, &mut twin] {
        k.set_param(1, 24.0);
        run_key(k, &noise(3, 10), &noise(4, 10));
    }
    assert_key_refused(&source, &mut target, &mut twin, "target warming up");
    // A stored slope change not yet started counts as a change running, on either side.
    let mut source = ran(params, 1);
    source.set_param(1, 48.0);
    assert_key_refused(&source, &mut ran(params, 11), &mut ran(params, 11), "source wants another slope");
    let source = ran(params, 1);
    let mut target = ran(params, 11);
    let mut twin = ran(params, 11);
    target.set_param(1, 48.0);
    twin.set_param(1, 48.0);
    assert_key_refused(&source, &mut target, &mut twin, "target wants another slope");
    // Running shapes that differ.
    let source = ran(&[(0, 120.0), (1, 48.0)], 1);
    assert_key_refused(&source, &mut ran(params, 11), &mut ran(params, 11), "other running shape");
}

#[test]
fn keyfilter_copy_refuses_while_corner_moves() {
    let params: &[(usize, f32)] = &[(0, 120.0), (1, 12.0), (2, 5000.0), (3, 12.0)];
    for index in [0usize, 2] {
        let mut source = ran(params, 1);
        source.set_param(index, if index == 0 { 400.0 } else { 2000.0 });
        run_key(&mut source, &noise(3, 10), &noise(4, 10));
        assert_key_refused(&source, &mut ran(params, 11), &mut ran(params, 11), &format!("corner {index} moving"));
        // Once the corner has arrived, the copy goes through.
        run_key(&mut source, &noise(3, SR as usize), &noise(4, SR as usize));
        let mut target = ran(params, 11);
        assert!(target.copy_state_from(&source), "corner {index} arrived: copied");
    }
}

// ---- C4 GainReduction and DualRelease copy_state_from ----

/// Piecewise steady wanted reductions (0..24 dB, some exactly 0) with key-loss toggles, one entry per sample.
fn wanted(seed: u64, frames: usize) -> Vec<(f32, bool)> {
    let r = noise(seed, frames / 100 + 1);
    let mut out = Vec::with_capacity(frames);
    let mut lost = false;
    for (i, v) in r.iter().enumerate() {
        let level = if i % 5 == 0 { 0.0 } else { (v.abs() * 24.0).min(24.0) };
        if i % 7 == 3 {
            lost = !lost;
        }
        let run = 50 + ((v.abs() * 4000.0) as usize % 2000);
        out.extend(std::iter::repeat_n((level, lost), run));
    }
    out.truncate(frames);
    out
}

fn reducer(open_ramp: Option<f32>) -> GainReduction {
    let mut g = GainReduction::new();
    g.prepare(SR);
    g.set_times(5.0, 80.0);
    g.set_open_ramp(open_ramp);
    g
}

fn dual() -> DualRelease {
    let mut d = DualRelease::new();
    d.prepare(SR);
    d.set_times(2.0, 60.0);
    d
}

#[test]
fn reducer_copy_continues_identically() {
    for open_ramp in [None, Some(3.0)] {
        let mut a = reducer(open_ramp);
        for (w, lost) in wanted(1, SR as usize) {
            a.next(w, lost);
        }
        let mut b = reducer(open_ramp);
        for (w, lost) in wanted(2, 999) {
            b.next(w, lost);
        }
        b.copy_state_from(&a);
        assert_eq!(b.reduction_db().to_bits(), a.reduction_db().to_bits(), "{open_ramp:?}: reduction copied");
        for (i, (w, lost)) in wanted(3, 2 * SR as usize).into_iter().enumerate() {
            assert_eq!(a.next(w, lost).to_bits(), b.next(w, lost).to_bits(), "GainReduction {open_ramp:?}, sample {i}");
        }
    }
    let mut a = dual();
    for (w, lost) in wanted(1, SR as usize) {
        a.next(w, lost);
    }
    let mut b = dual();
    for (w, lost) in wanted(2, 999) {
        b.next(w, lost);
    }
    b.copy_state_from(&a);
    assert_eq!(b.reduction_db().to_bits(), a.reduction_db().to_bits(), "DualRelease: reduction copied");
    for (i, (w, lost)) in wanted(3, 2 * SR as usize).into_iter().enumerate() {
        assert_eq!(a.next(w, lost).to_bits(), b.next(w, lost).to_bits(), "DualRelease, sample {i}");
    }
}

// ---- C5 every copy is allocation-free ----

#[test]
fn copies_are_allocation_free() {
    let line_a = line(4800, 480, &noise(1, 9000));
    let mut line_b = line(4800, 480, &noise(2, 10));
    let mut line_c = line(100, 480, &noise(2, 10));
    let max_a = window::<true>(1440, &noise(1, 3000));
    let mut max_b = window::<true>(1440, &noise(2, 10));
    let mut max_c = window::<true>(10, &noise(2, 10));
    let min_a = window::<false>(1440, &noise(1, 3000));
    let mut min_b = window::<false>(1440, &noise(2, 10));
    let key_a = ran(&[(0, 120.0), (1, 48.0), (2, 4000.0), (3, 48.0)], 1);
    let mut key_b = ran(&[(0, 120.0), (1, 48.0), (2, 4000.0), (3, 48.0)], 11);
    let mut key_c = ran(&[(0, 120.0), (1, 12.0)], 11);
    let gr_a = reducer(Some(3.0));
    let mut gr_b = reducer(None);
    let dual_a = dual();
    let mut dual_b = dual();
    let mut results = [false; 7];
    let ops = heap_ops_during(|| {
        results = [
            line_b.copy_from(&line_a),
            !line_c.copy_from(&line_a),
            max_b.copy_from(&max_a),
            !max_c.copy_from(&max_a),
            min_b.copy_from(&min_a),
            key_b.copy_state_from(&key_a),
            !key_c.copy_state_from(&key_a),
        ];
        gr_b.copy_state_from(&gr_a);
        dual_b.copy_state_from(&dual_a);
    });
    assert_eq!(ops, 0, "heap operations inside the copies");
    assert_eq!(results, [true; 7], "each copy did what it should");
}
