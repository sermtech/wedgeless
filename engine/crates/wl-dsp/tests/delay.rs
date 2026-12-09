//! The delay module (dsp/CONTRACT.md, FX targets, reverb and delay: "delay (wet only, zero latency)", tests D1-D11), both
//! flavors unless a test says otherwise, 48 kHz unless stated.
use wl_dsp::modules::delay;
use wl_dsp::error::DspError;
use wl_dsp::{filters, model, module, settle};

mod common;

use common::{K, heap_ops_during, max_step, numbers, run_stereo};
use delay::{Delay, Flavor};
use filters::{Alignment, magnitude_db, prewarp, shape};
use model::StereoMode;
use module::{BlockIo, Curve, KeyInput, Module, ProcessConfig, Scale, Unit};
use std::collections::VecDeque;
use std::f64::consts::PI;

const SR: u32 = 48_000;
const FLAVORS: [Flavor; 2] = [Flavor::Clean, Flavor::Tape];
const TIME: usize = 0;
const NOTE: usize = 1;
const BPM: usize = 2;
const WOW: usize = 10;
/// Quarter notes per note step, as the contract lists them (0 free).
const FACTORS: [f64; 14] = [0.0, 4.0, 2.0, 3.0, 4.0 / 3.0, 1.0, 1.5, 2.0 / 3.0, 0.5, 0.75, 1.0 / 3.0, 0.25, 0.375, 1.0 / 6.0];

fn make_at(flavor: Flavor, sample_rate: u32, params: &[(&str, f64)]) -> Delay {
    let mut m = Delay::with_flavor(flavor);
    m.prepare(&ProcessConfig { sample_rate, max_block: 1024, channels: 2, stereo: StereoMode::Linked }).unwrap();
    m.load_state(&numbers(params)).unwrap();
    m
}

fn make(flavor: Flavor, params: &[(&str, f64)]) -> Delay {
    make_at(flavor, SR, params)
}

/// D* by the contract: max(1, round(t x fs / 1000)).
fn d_star(time_ms: f64, sample_rate: u32) -> usize {
    ((time_ms * f64::from(sample_rate) / 1000.0).round() as usize).max(1)
}

struct Rng(u64);

impl Rng {
    /// Uniform in -1..1.
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
    }
}

fn noise(seed: u64, frames: usize, amp: f32) -> Vec<f32> {
    let mut rng = Rng(seed);
    (0..frames).map(|_| amp * rng.next()).collect()
}

fn sine_at(amp: f64, hz: f64, phase: f64, frames: usize) -> Vec<f32> {
    (0..frames).map(|n| (amp * (2.0 * PI * hz * n as f64 / f64::from(SR) + phase).sin()) as f32).collect()
}

/// A 10 ms 1 kHz burst at 48 kHz under a Hann window, peak exactly amp at its centre (sample 240).
fn burst(amp: f64) -> Vec<f32> {
    (0..480)
        .map(|n| {
            let window = 0.5 * (1.0 - (2.0 * PI * n as f64 / 480.0).cos());
            (amp * window * (2.0 * PI * 1000.0 * (n as f64 - 240.0) / f64::from(SR)).cos()) as f32
        })
        .collect()
}

/// One pass of the loop filter at 1 kHz, linear: the 12 dB/oct Butterworth high-pass and low-pass.
fn loop_gain_1k(hp_hz: f64, lp_hz: f64) -> f64 {
    let s = shape(12.0, Alignment::Butterworth);
    let db = magnitude_db(&s, prewarp(hp_hz, SR), 1000.0, SR, true) + magnitude_db(&s, prewarp(lp_hz, SR), 1000.0, SR, false);
    10f64.powf(db / 20.0)
}

fn db(x: f64) -> f64 {
    20.0 * x.log10()
}

fn peak(audio: &[f32]) -> f64 {
    audio.iter().fold(0.0f64, |m, s| m.max(f64::from(s.abs())))
}

fn first_non_zero(audio: &[f32]) -> Option<usize> {
    audio.iter().position(|s| *s != 0.0)
}

/// Stereo, in blocks of this size, calling between(block index, module) before each block.
fn run_blocks(m: &mut Delay, left: &mut [f32], right: &mut [f32], block: usize, mut between: impl FnMut(usize, &mut Delay)) {
    for (k, (l, r)) in left.chunks_mut(block).zip(right.chunks_mut(block)).enumerate() {
        between(k, m);
        m.process(&mut BlockIo { left: l, right: Some(r), key: KeyInput::Own });
    }
}

fn marks_time_ms(m: &Delay) -> f64 {
    m.curves(SR, 2, 16)
        .iter()
        .find_map(|c| match c {
            Curve::Marks { label, values } if label == "Time" => values.get("time_ms").copied(),
            _ => None,
        })
        .expect("a Time marks curve with time_ms")
}

/// The largest |audio| within half samples of each sample (a monotonic deque).
fn window_max(audio: &[f32], half: usize) -> Vec<f32> {
    let n = audio.len();
    let mut out = vec![0.0f32; n];
    let mut queue: VecDeque<usize> = VecDeque::new();
    let mut next = 0;
    for i in 0..n {
        let hi = (i + half).min(n - 1);
        while next <= hi {
            while queue.back().is_some_and(|&j| audio[j].abs() <= audio[next].abs()) {
                queue.pop_back();
            }
            queue.push_back(next);
            next += 1;
        }
        while queue.front().is_some_and(|&j| j + half < i) {
            queue.pop_front();
        }
        out[i] = audio[*queue.front().unwrap()].abs();
    }
    out
}

#[test]
fn d1_the_first_echo_is_at_exactly_d_star_and_feedback_0_is_a_bit_exact_delay() {
    for fs in [44_100u32, 48_000, 96_000] {
        for time in [1.0f32, 7.3, 350.0, 2000.0] {
            let d = d_star(f64::from(time), fs);
            let what = format!("{time} ms at {fs} Hz (D* {d})");
            let mut m = make_at(Flavor::Clean, fs, &[("time_ms", f64::from(time))]);
            assert_eq!(m.latency_samples(), 0, "{what}");
            let mut left = vec![0.0f32; d + 64];
            left[0] = 1.0;
            let mut right = left.clone();
            run_stereo(&mut m, &mut left, &mut right, K::Own);
            assert_eq!(first_non_zero(&left), Some(d), "{what}: left");
            assert_eq!(first_non_zero(&right), Some(d), "{what}: right");

            let mut m = make_at(Flavor::Clean, fs, &[("time_ms", f64::from(time)), ("feedback_pct", 0.0)]);
            let (x_l, x_r) = (noise(1, d + 4800, 0.9), noise(2, d + 4800, 0.9));
            let (mut left, mut right) = (x_l.clone(), x_r.clone());
            run_stereo(&mut m, &mut left, &mut right, K::Own);
            for i in 0..left.len() {
                let (want_l, want_r) = if i < d { (0.0, 0.0) } else { (x_l[i - d], x_r[i - d]) };
                assert!(left[i].to_bits() == want_l.to_bits() && right[i].to_bits() == want_r.to_bits(), "{what}: sample {i}");
            }
        }
    }
}

#[test]
fn d2_tempo_sync_gives_the_contract_time_for_every_bpm_and_note() {
    let mut m = make(Flavor::Clean, &[]);
    for bpm in 40..=240u32 {
        for note in 0..=13usize {
            m.set_param(BPM, bpm as f32);
            m.set_param(NOTE, note as f32);
            let want = if note == 0 { 350.0 } else { (60000.0 / f64::from(bpm) * FACTORS[note]).min(2000.0) };
            assert_eq!(marks_time_ms(&m), want, "bpm {bpm}, note {note}");
        }
    }
    m.set_param(BPM, 40.0);
    m.set_param(NOTE, 1.0);
    assert_eq!(marks_time_ms(&m), 2000.0, "note 1 at bpm 40");
    // D* through the audio: the first echo of an impulse.
    for bpm in [40u32, 97, 120, 173, 240] {
        for note in 1..=13usize {
            let t = (60000.0 / f64::from(bpm) * FACTORS[note]).min(2000.0);
            let d = d_star(t, SR);
            let mut m = make(Flavor::Clean, &[("bpm", f64::from(bpm)), ("note", note as f64)]);
            let mut left = vec![0.0f32; d + 8];
            left[0] = 1.0;
            let mut right = left.clone();
            run_stereo(&mut m, &mut left, &mut right, K::Own);
            assert_eq!(first_non_zero(&left), Some(d), "bpm {bpm}, note {note}");
        }
    }
}

#[test]
fn d3_each_echo_falls_by_feedback_times_the_loop_filter() {
    let amp = 0.1;
    let h = loop_gain_1k(20.0, 20000.0);
    let d = d_star(350.0, SR);
    for fb in [35.0, 90.0] {
        let mut m = make(Flavor::Clean, &[("feedback_pct", fb), ("loop_hp_hz", 20.0), ("loop_lp_hz", 20000.0), ("cross_pct", 0.0)]);
        let mut left = vec![0.0f32; 7 * d];
        left[..480].copy_from_slice(&burst(amp));
        let mut right = left.clone();
        run_stereo(&mut m, &mut left, &mut right, K::Own);
        for k in 1..=6usize {
            let want = amp * (fb / 100.0 * h).powi(k as i32 - 1);
            for (side, audio) in [("left", &left), ("right", &right)] {
                let got = peak(&audio[k * d - 100..k * d + 580]);
                let error = db(got / want);
                assert!(error.abs() <= 0.05, "feedback {fb}, echo {k}, {side}: {error:+.4} dB");
            }
        }
    }
}

#[test]
fn d4_the_guard_keeps_60_s_of_full_scale_noise_at_feedback_95_bounded() {
    for flavor in FLAVORS {
        let bound = if flavor == Flavor::Clean { 1.0 } else { 1.25 };
        let mut m = make(flavor, &[("feedback_pct", 95.0)]);
        let (mut rng_l, mut rng_r) = (Rng(21), Rng(22));
        let mut events = 0u32;
        let (mut left, mut right) = (vec![0.0f32; 1024], vec![0.0f32; 1024]);
        let mut worst = 0.0f32;
        for _ in 0..(60 * SR as usize).div_ceil(1024) {
            for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                *l = rng_l.next();
                *r = rng_r.next();
            }
            m.process(&mut BlockIo { left: &mut left, right: Some(&mut right), key: KeyInput::Own });
            for s in left.iter().chain(&right) {
                assert!(s.is_finite(), "{flavor:?}: a non-finite sample");
                worst = worst.max(s.abs());
            }
            events += m.meter().events;
        }
        assert!(worst <= bound, "{flavor:?}: |output| reached {worst}");
        if flavor == Flavor::Clean {
            assert!(events > 0, "clean: the guard never engaged");
        } else {
            assert_eq!(events, 0, "tape reports no guard episodes");
        }
    }
}

/// The output of a stereo run with a param change before the block starting at change_at; blocks of 64.
fn run_with_change(flavor: Flavor, params: &[(&str, f64)], left: &[f32], right: &[f32], change_at: usize, change: (usize, f32)) -> (Vec<f32>, Vec<f32>) {
    let mut m = make(flavor, params);
    let (mut l, mut r) = (left.to_vec(), right.to_vec());
    run_blocks(&mut m, &mut l, &mut r, 64, |k, m| {
        if k * 64 == change_at {
            m.set_param(change.0, change.1);
        }
    });
    (l, r)
}

/// The two moves of D5 and D6: (start params, the change, D before, D after).
fn time_moves() -> [(Vec<(&'static str, f64)>, (usize, f32), usize, usize); 2] {
    [
        (vec![("time_ms", 100.0), ("feedback_pct", 0.0), ("wow_pct", 0.0)], (TIME, 300.0), 4800, 14400),
        (vec![("note", 5.0), ("bpm", 120.0), ("feedback_pct", 0.0), ("wow_pct", 0.0)], (NOTE, 8.0), 24000, 12000),
    ]
}

#[test]
fn d5_a_clean_time_change_crossfades_the_taps_over_50_ms_without_a_click() {
    let change_at = SR as usize;
    let frames = 2 * SR as usize;
    let tone = sine_at(0.5, 1000.0, 0.0, frames);
    let natural = max_step(&tone);
    let (x_l, x_r) = (noise(5, frames, 0.5), noise(6, frames, 0.5));
    for (params, change, before, after) in time_moves() {
        let what = format!("{change:?}");
        let (l, r) = run_with_change(Flavor::Clean, &params, &tone, &tone, change_at, change);
        let step = max_step(&l).max(max_step(&r));
        assert!(step <= 1.05 * natural, "{what}: largest step {step} over {natural}");
        let (l, _) = run_with_change(Flavor::Clean, &params, &x_l, &x_r, change_at, change);
        assert_eq!(l[change_at - 1].to_bits(), x_l[change_at - 1 - before].to_bits(), "{what}: before the change");
        let last_mixed = (change_at..frames).rev().find(|&i| l[i].to_bits() != x_l[i - after].to_bits()).expect("a fade");
        let fade = (last_mixed + 1 - change_at) as i64;
        assert!((fade - 2400).abs() <= 1, "{what}: the fade lasts {fade} samples");
    }
}

#[test]
fn d6_a_tape_time_change_glides_within_the_rate_limits() {
    const P: usize = 32768;
    let change_at = SR as usize;
    let tone = sine_at(0.5, 1000.0, 0.0, 2 * SR as usize);
    let natural = max_step(&tone);
    for (params, change, before, after) in time_moves() {
        let what = format!("{change:?}");
        let (l, r) = run_with_change(Flavor::Tape, &params, &tone, &tone, change_at, change);
        let step = max_step(&l).max(max_step(&r));
        assert!(step <= 1.5 * 1.05 * natural, "{what}: largest step {step} over {natural}");

        // A sawtooth of ramps: the tape output reads sat(x) at n - D(n), so D(n) = n - m with m from the inverted sample.
        let delta = before.abs_diff(after) as f64;
        let budget = (5.0 * 150.0 * f64::from(SR) / 1000.0).round() as usize + (delta / 0.5).ceil() as usize;
        let frames = change_at + budget + SR as usize;
        let ramp: Vec<f32> = (0..frames).map(|n| ((n % P) as f64 / P as f64 - 0.5) as f32).collect();
        let (l, _) = run_with_change(Flavor::Tape, &params, &ramp, &ramp, change_at, change);
        let position = |n: usize| -> Option<f64> {
            let y = f64::from(l[n]);
            let m = y / (1.0 - y * y).sqrt() * P as f64 + 0.5 * P as f64;
            (4.0..=P as f64 - 4.0).contains(&m).then(|| (n as f64 - m).rem_euclid(P as f64))
        };
        let mut last: Option<f64> = None;
        let mut arrived: Option<usize> = None;
        for n in change_at - SR as usize / 2..frames {
            let Some(d) = position(n) else {
                last = None;
                continue;
            };
            if n < change_at {
                assert!((d - before as f64).abs() < 0.01, "{what}: D {d} before the change at sample {n}");
            }
            if let Some(previous) = last {
                let rate = 1.0 - (d - previous);
                assert!((0.49..=1.51).contains(&rate), "{what}: read rate {rate} at sample {n}");
            }
            last = Some(d);
            let near = (d - after as f64).abs() <= 1.0;
            match (near, arrived) {
                (true, None) => arrived = Some(n),
                (false, Some(at)) => panic!("{what}: D left the target again at sample {n} (arrived at {at})"),
                _ => {}
            }
        }
        let arrived = arrived.expect("D reaches D*");
        assert!(arrived - change_at <= budget, "{what}: D within 1 sample after {} samples, budget {budget}", arrived - change_at);
    }
}

#[test]
fn d7_ducking_takes_12_db_off_a_tone_10_db_over_the_threshold_and_releases_on_time() {
    for flavor in FLAVORS {
        let onset = SR as usize / 10;
        let stop = onset + SR as usize / 2;
        let frames = stop + 2 * SR as usize;
        let mut input = vec![0.0f32; frames];
        input[onset..stop].copy_from_slice(&sine_at(lin(-20.0), 1000.0, 0.0, stop - onset));
        let base = [("time_ms", 10.0), ("feedback_pct", 0.0), ("duck_threshold_db", -30.0)];
        let mut ducked = make(flavor, &[base.as_slice(), &[("duck_db", 12.0)]].concat());
        let mut plain = make(flavor, &base);
        let (mut a_l, mut a_r, mut b_l, mut b_r) = (input.clone(), input.clone(), input.clone(), input.clone());
        let mut reduction = vec![0.0f32; frames];
        for i in 0..frames {
            ducked.process(&mut BlockIo { left: &mut a_l[i..i + 1], right: Some(&mut a_r[i..i + 1]), key: KeyInput::Own });
            reduction[i] = ducked.meter().gr_now_db[0];
        }
        run_stereo(&mut plain, &mut b_l, &mut b_r, K::Own);
        let at = onset + SR as usize / 20;
        let n = (at - 24..=at + 24).max_by(|&i, &j| b_l[i].abs().total_cmp(&b_l[j].abs())).unwrap();
        let drop = db(f64::from(a_l[n] / b_l[n]));
        assert!((drop + 12.0).abs() <= 0.3, "{flavor:?}: {drop:+.3} dB 50 ms after onset");
        let limit = (2.31 * 250.0 * f64::from(SR) / 1000.0) as usize + 2;
        assert!(reduction[stop + limit] < 1.2, "{flavor:?}: {} dB of reduction {limit} samples after the input stopped", reduction[stop + limit]);
        assert!(reduction[stop - 1] > 11.0, "{flavor:?}: the meter shows the reduction ({})", reduction[stop - 1]);
    }
}

fn lin(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// The tape loop saturation x / sqrt(1 + x^2).
fn sat(x: f64) -> f64 {
    x / (1.0 + x * x).sqrt()
}

#[test]
fn d8_cross_100_sends_every_repeat_to_the_other_side() {
    let amp = 0.1;
    let h = loop_gain_1k(20.0, 20000.0);
    let d = d_star(100.0, SR);
    for flavor in FLAVORS {
        let mut m = make(
            flavor,
            &[("cross_pct", 100.0), ("feedback_pct", 50.0), ("time_ms", 100.0), ("loop_hp_hz", 20.0), ("loop_lp_hz", 20000.0)],
        );
        let mut left = vec![0.0f32; 4 * d + 1000];
        left[..480].copy_from_slice(&burst(amp));
        let mut right = vec![0.0f32; left.len()];
        run_stereo(&mut m, &mut left, &mut right, K::Own);
        // Tape writes sat(w), so its expectation applies the saturation once per pass (its peak is sat of the peak).
        let mut want = if flavor == Flavor::Tape { sat(amp) } else { amp };
        for k in 1..=3usize {
            let (on, off) = if k % 2 == 1 { (&left, &right) } else { (&right, &left) };
            let got = peak(&on[k * d - 100..k * d + 580]);
            let error = db(got / want);
            assert!(error.abs() <= 0.05, "{flavor:?}: echo {k} {error:+.4} dB");
            let leak = peak(&off[k * d - 100..k * d + 580]);
            assert!(leak <= want * 1e-3, "{flavor:?}: echo {k} on the other side at {leak}");
            want = if flavor == Flavor::Tape { sat(0.5 * h * want) } else { 0.5 * h * want };
        }
    }
}

#[test]
fn d9_adopt_continues_bit_exact_and_refuses_during_transitions() {
    for flavor in FLAVORS {
        let params = [("feedback_pct", 80.0)];
        let mut from = make(flavor, &params);
        let (mut l, mut r) = (noise(31, 2 * SR as usize, 0.5), noise(32, 2 * SR as usize, 0.5));
        run_stereo(&mut from, &mut l, &mut r, K::Own);
        let mut to = make(flavor, &params);
        assert!(to.adopt_state(&from), "{flavor:?}: equal settings adopt");
        let (mut a_l, mut a_r) = (noise(33, SR as usize, 0.5), noise(34, SR as usize, 0.5));
        let (mut b_l, mut b_r) = (a_l.clone(), a_r.clone());
        run_stereo(&mut from, &mut a_l, &mut a_r, K::Own);
        run_stereo(&mut to, &mut b_l, &mut b_r, K::Own);
        let same = a_l.iter().chain(&a_r).zip(b_l.iter().chain(&b_r)).all(|(a, b)| a.to_bits() == b.to_bits());
        assert!(same, "{flavor:?}: the adopted copy continues bit-exact");

        let mut other_time = make(flavor, &[("feedback_pct", 80.0), ("time_ms", 400.0)]);
        assert!(!other_time.adopt_state(&from), "{flavor:?}: a different time refuses");
        // From in a transition (a tap fade or a glide) toward 500 ms; self already at 500 ms.
        from.set_param(TIME, 500.0);
        let (mut l, mut r) = (vec![0.1f32; 100], vec![0.1f32; 100]);
        run_stereo(&mut from, &mut l, &mut r, K::Own);
        let mut target = make(flavor, &[("feedback_pct", 80.0), ("time_ms", 500.0)]);
        assert!(!target.adopt_state(&from), "{flavor:?}: refuses while from fades or glides");
        // Self in a transition.
        let mut moving = make(flavor, &params);
        moving.set_param(TIME, 500.0);
        let (mut l, mut r) = (vec![0.1f32; 100], vec![0.1f32; 100]);
        run_stereo(&mut moving, &mut l, &mut r, K::Own);
        let mut settled = make(flavor, &[("feedback_pct", 80.0), ("time_ms", 500.0)]);
        assert!(!moving.adopt_state(&settled), "{flavor:?}: refuses while self fades or glides");
        let (mut l, mut r) = (vec![0.1f32; 64], vec![0.1f32; 64]);
        run_stereo(&mut settled, &mut l, &mut r, K::Own);
        assert!(!make(Flavor::Clean, &params).adopt_state(&make(Flavor::Tape, &params)), "another flavor refuses");
    }
}

#[test]
fn d10_moving_any_continuous_param_end_to_end_in_100_ms_does_not_click() {
    let names = ["feedback_pct", "cross_pct", "loop_hp_hz", "loop_lp_hz", "duck_db", "duck_threshold_db", "duck_release_ms", "wow_pct"];
    let lead = 3 * SR as usize;
    let move_frames = SR as usize / 10;
    let frames = lead + move_frames + SR as usize;
    let left_in = sine_at(lin(-12.0), 1000.0, 0.0, frames);
    let right_in = sine_at(lin(-12.0), 1000.0, PI / 2.0, frames);
    let omega = 2.0 * PI * 1000.0 / f64::from(SR);
    let half = SR as usize * 25 / 1000;
    let mut failures = Vec::new();
    for flavor in FLAVORS {
        for name in names {
            let probe = Delay::new();
            let index = probe.params().iter().position(|p| p.name == name).unwrap();
            let info = probe.params()[index];
            let mut params = vec![(name, f64::from(info.min))];
            if name == "duck_threshold_db" || name == "duck_release_ms" {
                params.push(("duck_db", 12.0));
            }
            // The steepness of the steady output at the end value: R7's bound assumes a sine (factor 1); the tape loop
            // saturation squares a tone fed back at high feedback, so its own steady steps set the floor there.
            let mut end_params = params.clone();
            end_params[0].1 = f64::from(info.max);
            let mut steady = make(flavor, &end_params);
            let (mut l, mut r) = (left_in.clone(), right_in.clone());
            run_stereo(&mut steady, &mut l, &mut r, K::Own);
            let mut steepness = 1.0f64;
            for audio in [&l, &r] {
                let around = window_max(audio, half);
                for n in frames - SR as usize..frames {
                    let step = f64::from((audio[n] - audio[n - 1]).abs());
                    steepness = steepness.max(step / (omega * f64::from(around[n])));
                }
            }
            if steepness > 1.0 {
                println!("{flavor:?} {name} at {}: steady steepness {steepness:.4}", info.max);
            }
            let mut m = make(flavor, &params);
            let (mut l, mut r) = (left_in.clone(), right_in.clone());
            run_blocks(&mut m, &mut l, &mut r, 16, |k, m| {
                let start = k * 16;
                if (lead..lead + move_frames).contains(&start) {
                    let share = (start - lead + 16) as f32 / move_frames as f32;
                    m.set_param(index, info.min + (info.max - info.min) * share.min(1.0));
                }
            });
            for (side, audio) in [("left", &l), ("right", &r)] {
                let around = window_max(audio, half);
                for n in lead..frames {
                    let step = f64::from((audio[n] - audio[n - 1]).abs());
                    let bound = 1.1 * steepness * omega * f64::from(around[n]);
                    if step > bound {
                        failures.push(format!("{flavor:?} {name} {side}: step {step:.5} over {bound:.5} at sample {n}"));
                        break;
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn d11_every_audio_path_is_allocation_free_and_a_non_finite_input_recovers_after_reset() {
    for flavor in FLAVORS {
        let mut m = make(flavor, &[("duck_db", 12.0)]);
        let mut other = make(flavor, &[("duck_db", 12.0)]);
        let params: Vec<_> = m.params().to_vec();
        let (mut l, mut r) = (noise(41, 1024, 1.0), noise(42, 1024, 1.0));
        let ops = heap_ops_during(|| {
            for round in 0..80usize {
                for (index, info) in params.iter().enumerate() {
                    let value = if (round + index) % 2 == 0 { info.max } else { info.min };
                    m.set_param(index, value);
                }
                let frames = 1 + (round * 97) % 1024;
                m.process(&mut BlockIo { left: &mut l[..frames], right: Some(&mut r[..frames]), key: KeyInput::Own });
                let _ = m.meter();
                let _ = other.adopt_state(&m);
                if round % 10 == 9 {
                    l[0] = f32::NAN;
                    m.reset();
                }
            }
        });
        assert_eq!(ops, 0, "{flavor:?}: heap operations inside audio calls");

        let params = [("feedback_pct", 60.0), ("time_ms", 20.0), ("wow_pct", 50.0)];
        let mut m = make(flavor, &params);
        let mut l: Vec<f32> = (0..4096).map(|i| if i % 7 == 0 { f32::NAN } else { f32::INFINITY }).collect();
        let mut r = l.clone();
        run_stereo(&mut m, &mut l, &mut r, K::Own);
        assert!(l.iter().any(|s| !s.is_finite()), "{flavor:?}: the poison reaches the output");
        m.reset();
        let mut fresh = make(flavor, &params);
        let (mut a_l, mut a_r) = (noise(43, SR as usize, 0.5), noise(44, SR as usize, 0.5));
        let (mut b_l, mut b_r) = (a_l.clone(), a_r.clone());
        run_stereo(&mut m, &mut a_l, &mut a_r, K::Own);
        run_stereo(&mut fresh, &mut b_l, &mut b_r, K::Own);
        assert!(a_l.iter().chain(&a_r).all(|s| s.is_finite()), "{flavor:?}: finite after reset");
        let same = a_l.iter().chain(&a_r).zip(b_l.iter().chain(&b_r)).all(|(a, b)| a.to_bits() == b.to_bits());
        assert!(same, "{flavor:?}: after reset the output equals a fresh instance's");
    }
}

#[test]
fn descriptions_curves_settle_and_flavors_follow_the_contract() {
    let m = Delay::new();
    assert_eq!((m.label(), m.category()), ("Delay", "delay"));
    assert_eq!(m.flavors(), &["clean", "tape"]);
    assert_eq!(m.stereo_modes(), &[StereoMode::Linked]);
    let mut flavored = Delay::new();
    assert!(flavored.set_flavor(Some("tape")).is_ok() && flavored.flavor() == Flavor::Tape);
    assert!(
        matches!(flavored.set_flavor(Some("warm")), Err(DspError::BadValue { .. })) && flavored.flavor() == Flavor::Tape,
        "an unknown flavor is BadValue (as reverb) and changes nothing"
    );
    assert!(flavored.set_flavor(None).is_ok() && flavored.flavor() == Flavor::Clean);
    let want: [(&str, &str, Unit, Scale, u8, &str); 11] = [
        ("time_ms", "Time", Unit::Ms, Scale::Log, 0, ""),
        ("note", "Sync", Unit::None, Scale::Linear, 0, ""),
        ("bpm", "Tempo", Unit::Bpm, Scale::Linear, 1, ""),
        ("feedback_pct", "Feedback", Unit::Pct, Scale::Linear, 0, ""),
        ("cross_pct", "Cross", Unit::Pct, Scale::Linear, 0, ""),
        ("loop_hp_hz", "Loop low cut", Unit::Hz, Scale::Log, 0, "Loop"),
        ("loop_lp_hz", "Loop high cut", Unit::Hz, Scale::Log, 0, "Loop"),
        ("duck_db", "Duck", Unit::Db, Scale::Linear, 1, "Ducking"),
        ("duck_threshold_db", "Duck threshold", Unit::Db, Scale::Linear, 1, "Ducking"),
        ("duck_release_ms", "Duck release", Unit::Ms, Scale::Log, 0, "Ducking"),
        ("wow_pct", "Wow", Unit::Pct, Scale::Linear, 0, "Tape"),
    ];
    let ranges = [(1.0, 2000.0, 350.0), (0.0, 13.0, 0.0), (40.0, 240.0, 120.0), (0.0, 95.0, 35.0), (0.0, 100.0, 0.0), (20.0, 2000.0, 100.0), (1000.0, 20000.0, 6000.0), (0.0, 24.0, 0.0), (-60.0, 0.0, -30.0), (20.0, 1000.0, 250.0), (0.0, 100.0, 20.0)];
    for (index, ((name, label, unit, scale, decimals, group), (min, max, default))) in want.iter().zip(ranges).enumerate() {
        let info = m.params()[index];
        assert_eq!((info.name, info.min, info.max, info.default), (*name, min, max, default), "param {index}");
        let meta = m.param_meta(index);
        assert_eq!((meta.label, meta.unit, meta.scale, meta.decimals, meta.group), (*label, *unit, *scale, *decimals, *group), "{name}");
    }
    let note_labels: Vec<&str> = m.param_meta(NOTE).labels.iter().map(|(_, text)| *text).collect();
    assert_eq!(note_labels, ["Free", "1/1", "1/2", "1/2 dotted", "1/2 triplet", "1/4", "1/4 dotted", "1/4 triplet", "1/8", "1/8 dotted", "1/8 triplet", "1/16", "1/16 dotted", "1/16 triplet"]);
    assert_eq!(m.param_steps(NOTE), (0..=13).map(|s| s as f32).collect::<Vec<_>>().as_slice());
    assert_eq!(m.param_meta(TIME).depends.map(|d| (d.param, d.values.to_vec())), Some(("note", vec![0.0])));
    assert_eq!(m.param_meta(BPM).depends.map(|d| (d.param, d.values.to_vec())), Some(("note", (1..=13).map(|s| s as f32).collect())));
    assert_eq!(m.param_meta(4).labels, &[(100.0, "Ping-pong")]);
    assert_eq!(m.param_meta(7).labels, &[(0.0, "Off")]);
    assert!(m.param_meta(WOW).labels.is_empty());

    let params = [("time_ms", 200.0), ("feedback_pct", 50.0), ("loop_hp_hz", 150.0), ("loop_lp_hz", 8000.0), ("duck_db", 6.0), ("duck_release_ms", 300.0)];
    let m = make(Flavor::Tape, &params);
    let curves = m.curves(SR, 2, 64);
    let (freq, _) = module::curve_axes(SR, 64);
    let s = shape(12.0, Alignment::Butterworth);
    match &curves[0] {
        Curve::Response { label, db } => {
            assert_eq!(label, "Loop filter");
            for (f, got) in freq.iter().zip(db) {
                let want = magnitude_db(&s, prewarp(150.0, SR), *f, SR, true) + magnitude_db(&s, prewarp(8000.0, SR), *f, SR, false);
                assert!((got - want).abs() <= 0.01, "loop filter at {f} Hz: {got} vs {want}");
            }
        }
        other => panic!("first curve {other:?}"),
    }
    assert_eq!(marks_time_ms(&m), 200.0);
    let ms = settle::repeats_ms(200.0, 0.5) + settle::ring_ms(&s, 150.0, SR) + settle::ring_ms(&s, 8000.0, SR) + settle::reducer_ms(5.0, 300.0, 6.0);
    assert_eq!(m.settle_samples(), settle::frames(ms, SR));
    let quiet = make(Flavor::Clean, &[("time_ms", 200.0), ("feedback_pct", 0.0), ("duck_db", 0.0)]);
    let ms = 200.0 + settle::ring_ms(&s, 100.0, SR) + settle::ring_ms(&s, 6000.0, SR);
    assert_eq!(quiet.settle_samples(), settle::frames(ms, SR));
}
