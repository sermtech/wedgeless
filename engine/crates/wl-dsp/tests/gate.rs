//! The gate module through the Module trait (dsp/CONTRACT.md, Built-in modules, gate).
use wl_dsp::model::{ParamMap, ParamValue, StereoMode};
use wl_dsp::module::{ALL_STEREO_MODES, BlockIo, KeyInput, Module, ModuleMeter};
use wl_dsp::modules::gate::Gate;

mod common;
use common::*;

fn make_ch(params: &[(&str, f64)], channels: usize) -> Gate {
    prepared(Gate::new(), channels, params)
}

fn make(params: &[(&str, f64)]) -> Gate {
    make_ch(params, 1)
}

const BASE: [(&str, f64); 6] = [
    ("threshold_db", -40.0),
    ("hysteresis_db", 4.0),
    ("range_db", 40.0),
    ("attack_ms", 1.0),
    ("hold_ms", 0.0),
    ("release_ms", 5.0),
];

fn with<'a>(changes: &[(&'a str, f64)]) -> Vec<(&'a str, f64)> {
    let mut all: Vec<(&str, f64)> = BASE.to_vec();
    for (name, value) in changes {
        match all.iter_mut().find(|(n, _)| n == name) {
            Some(entry) => entry.1 = *value,
            None => all.push((name, *value)),
        }
    }
    all
}

#[test]
fn describes_fifteen_parameters_with_the_contract_ranges_and_no_latency() {
    let m = Gate::new();
    let info: Vec<_> = m.params().iter().map(|p| (p.name, p.min, p.max, p.default)).collect();
    assert_eq!(
        info,
        [
            ("threshold_db", -80.0, 0.0, -40.0),
            ("hysteresis_db", 0.0, 12.0, 4.0),
            ("range_db", 0.0, 90.0, 40.0),
            ("attack_ms", 0.05, 50.0, 1.0),
            ("hold_ms", 0.0, 2000.0, 50.0),
            ("release_ms", 5.0, 4000.0, 200.0),
            ("mode", 0.0, 2.0, 0.0),
            ("ratio", 1.0, 10.0, 2.0),
            ("knee_db", 0.0, 24.0, 0.0),
            ("sc_hp_hz", 20.0, 5000.0, 80.0),
            ("sc_hp_slope", 0.0, 48.0, 0.0),
            ("sc_lp_hz", 200.0, 20000.0, 12000.0),
            ("sc_lp_slope", 0.0, 48.0, 0.0),
            ("link_pct", 0.0, 100.0, 100.0),
            ("ms_focus", 0.0, 4.0, 0.0),
        ]
    );
    let d = Gate::default();
    assert_eq!(d.latency_samples(), 0);
    assert_eq!(d.type_version(), 1);
    assert!(d.flavors().is_empty());
    assert_eq!(d.stereo_modes(), &ALL_STEREO_MODES);
    let steps: Vec<&[f32]> = (0..15).map(|i| d.param_steps(i)).collect();
    for (index, s) in steps.iter().enumerate() {
        let want: &[f32] = match index {
            6 => &[0.0, 1.0, 2.0],
            10 | 12 => &[0.0, 12.0, 24.0, 48.0],
            14 => &[0.0, 1.0, 2.0, 3.0, 4.0],
            _ => &[],
        };
        assert_eq!(*s, want, "steps of param {index}");
    }
    let mut m = Gate::new();
    m.set_param(2, 500.0);
    assert_eq!(m.param(2), 90.0, "clamped to the range");
    m.set_param(2, f32::NAN);
    assert_eq!(m.param(2), 90.0, "non-finite is ignored");
    // Discrete params go to the nearest step, a tie going up, in set_param and load_state alike.
    for (index, value, want) in [(6, 0.5, 1.0), (6, 1.4, 1.0), (6, 9.0, 2.0), (10, 6.0, 12.0), (12, 36.0, 48.0), (14, 2.5, 3.0), (14, -1.0, 0.0)] {
        let mut m = Gate::new();
        m.set_param(index, value);
        assert_eq!(m.param(index), want, "set_param {index} {value}");
        let mut m = Gate::new();
        let name = m.params()[index].name;
        load(&mut m, &[(name, f64::from(value))]);
        assert_eq!(m.param(index), want, "load_state {index} {value}");
    }
    // settle_samples (Settle table): gate attack; expander and ducker reducer_ms(attack, release, range_db), release 200 and
    // range 40 here: ln(400) x 2 + 1.75 x sqrt(2 x 200) = 47 ms.
    let mut m = make(&[("attack_ms", 2.0)]);
    assert_eq!(m.settle_samples(), 96 + 2);
    load(&mut m, &[("mode", 1.0)]);
    assert_eq!(m.settle_samples(), 2255 + 2);
    load(&mut m, &[("mode", 2.0)]);
    assert_eq!(m.settle_samples(), 2255 + 2);
}

#[test]
fn load_state_refuses_unknown_names_and_non_numbers_and_changes_nothing() {
    let mut m = Gate::new();
    let mut bad = ParamMap::new();
    bad.insert("range_db".to_string(), ParamValue::Number(10.0));
    bad.insert("nope".to_string(), ParamValue::Number(1.0));
    assert!(m.load_state(&bad).is_err());
    assert_eq!(m.param(2), 40.0);
    let mut bad = ParamMap::new();
    bad.insert("range_db".to_string(), ParamValue::Number(f64::NAN));
    assert!(m.load_state(&bad).is_err());
    let mut bad = ParamMap::new();
    bad.insert("range_db".to_string(), ParamValue::Text("x".to_string()));
    assert!(m.load_state(&bad).is_err());
    assert_eq!(m.param(2), 40.0);
    load(&mut m, &[("range_db", 12.0)]);
    assert_eq!(m.save_state().get("range_db"), Some(&ParamValue::Number(12.0)));
}

/// Samples the detector holds a peak for at 48 kHz (25 ms).
const PEAK_HOLD: usize = 1200;

#[test]
fn a_low_tone_just_above_threshold_does_not_chatter() {
    // threshold -40, hysteresis 4, range 40, release 5 ms, hold 0; the key is a sine 2 dB above threshold
    // and the audio is 1.0, so the output is the gain itself.
    for hz in [40.0f32, 60.0] {
        let mut m = make(&with(&[]));
        let key = sine(lin(-38.0), hz, 0, 96_000);
        let mut gain = vec![1.0f32; 96_000];
        run(&mut m, &mut gain, K::Ext(&key));
        let worst = gain[4800..].iter().fold(1.0f32, |a, &x| a.min(x));
        assert!(worst >= lin(-0.5), "{hz} Hz: the open gate dipped to {} dB", db(worst));
    }
}

#[test]
fn opening_is_a_linear_ramp_fully_open_within_attack_ms_plus_2_samples() {
    for attack in [0.05f64, 1.0] {
        let mut m = make(&with(&[("attack_ms", attack)]));
        let closed = gains(&mut m, 1e-4, 20_000, K::Own)[19_999];
        assert!((db(closed) + 40.0).abs() < 0.05, "closed first");
        let g = gains(&mut m, 0.5, 400, K::Own);
        assert!(g[0] > closed * 1.01, "attack {attack} ms: the first sample over threshold already moves");
        let open_at = g.iter().position(|&x| x == 1.0).unwrap() + 1;
        assert!(open_at as f64 <= attack * 48.0 + 2.0, "attack {attack} ms: fully open after {open_at} samples");
        assert!(g[open_at - 1..].iter().all(|&x| x == 1.0), "and stays open");
        // The slew rises 1 / N per sample and its last step lands on the open gain, so that step can be shorter.
        let step = g[0] - closed;
        assert!((f64::from(step) - 1.0 / (attack * 48.0).round().max(1.0)).abs() < 1e-5, "attack {attack} ms: 1 / N per sample");
        assert!(g[..open_at - 1].windows(2).all(|w| ((w[1] - w[0]) - step).abs() < 1e-5), "linear in gain");
        assert!(g[open_at - 1] - g[open_at.max(2) - 2] <= step + 1e-6, "the landing step is no larger");
    }
}

#[test]
fn closing_starts_25_ms_plus_hold_after_the_last_key_sample_at_the_close_level() {
    for hold_ms in [0.0f64, 100.0] {
        let hold = (hold_ms * 48.0) as usize;
        let mut m = make(&with(&[("hold_ms", hold_ms)]));
        gains(&mut m, 0.5, 4800, K::Own);
        // The last sample at or above the close level was the one before this block.
        let g = gains(&mut m, 1e-4, 20_000, K::Own);
        let start = PEAK_HOLD - 1 + hold;
        assert!(g[..start].iter().all(|&x| x == 1.0), "hold {hold_ms} ms: open until sample {start}");
        assert!(g[start] < 1.0, "hold {hold_ms} ms: closing at sample {start}");
    }
}

#[test]
fn release_closes_the_gate_with_the_release_time_constant() {
    let mut m = make(&with(&[("attack_ms", 1.0), ("release_ms", 50.0)]));
    gains(&mut m, 0.5, 20_000, K::Own);
    let g = gains(&mut m, 1e-4, 20_000, K::Own);
    let red = |n: usize| -db(g[n]);
    // Closing starts 25 ms after the level drops; tau samples later one time constant has passed.
    let tau = 2400;
    let at = PEAK_HOLD - 1 + tau - 1;
    assert!((red(at) - 40.0 * (1.0 - (-1.0f32).exp())).abs() < 0.01, "reduction after one time constant was {}", red(at));
    assert!(red(19_999) > 39.9);
}

#[test]
fn hold_keeps_the_gate_open_for_hold_ms_after_the_level_drops() {
    let mut m = make(&with(&[("hold_ms", 100.0), ("release_ms", 5.0)]));
    gains(&mut m, 0.5, 10_000, K::Own);
    let g = gains(&mut m, 1e-4, 12_000, K::Own);
    let hold = 4800;
    assert!(g[..PEAK_HOLD - 1 + hold].iter().all(|&x| x == 1.0), "open and unreduced for the peak hold and the whole hold");
    let after = PEAK_HOLD - 1 + hold + 1500;
    assert!(g[after] < lin(-38.0), "closes at the release rate after the hold: {}", db(g[after]));
}

#[test]
fn range_sets_how_far_a_closed_gate_attenuates() {
    for range in [0.0f32, 12.0, 90.0] {
        let mut m = make(&with(&[("range_db", range as f64)]));
        let g = gains(&mut m, 1e-3, 48_000, K::Own);
        assert!((db(g[47_999]) + range).abs() < 0.05, "range {range}: closed gain was {} dB", db(g[47_999]));
    }
}

#[test]
fn hysteresis_closes_below_threshold_minus_hysteresis_and_opens_at_threshold() {
    // threshold -20 dB = 0.1; hysteresis 6 dB closes below 0.0501
    let mut m = make(&with(&[("threshold_db", -20.0), ("hysteresis_db", 6.0)]));
    let g = gains(&mut m, 0.07, 8000, K::Own);
    assert!((db(g[7999]) + 40.0).abs() < 0.05, "between the two levels a closed gate stays closed");
    gains(&mut m, 0.5, 4000, K::Own);
    let g = gains(&mut m, 0.07, 8000, K::Own);
    assert_eq!(g[7999], 1.0, "between the two levels an open gate stays open");
    let g = gains(&mut m, 0.04, 8000, K::Own);
    assert!((db(g[7999]) + 40.0).abs() < 0.05, "below the close level it closes");
    let mut m = make(&with(&[("threshold_db", -20.0), ("hysteresis_db", 0.0)]));
    gains(&mut m, 0.5, 4000, K::Own);
    let g = gains(&mut m, 0.07, 8000, K::Own);
    assert!((db(g[7999]) + 40.0).abs() < 0.05, "no hysteresis: closes just below the threshold");
}

#[test]
fn an_external_key_decides_not_the_audio() {
    let mut m = make(&with(&[]));
    let quiet_key = vec![1e-4f32; 8000];
    let mut audio = vec![0.2f32; 8000];
    run(&mut m, &mut audio, K::Ext(&quiet_key));
    assert!((db(audio[7999] / 0.2) + 40.0).abs() < 0.05, "loud audio, quiet key: closed");
    let loud_key = vec![0.5f32; 8000];
    let mut audio = vec![1e-4f32; 8000];
    run(&mut m, &mut audio, K::Ext(&loud_key));
    assert_eq!(audio[7999], 1e-4, "quiet audio, loud key: open");
}

#[test]
fn a_lost_key_opens_over_release_ms_with_no_step_and_a_returning_key_uses_attack_again() {
    // closed 40 dB, release 100 ms (4800 samples); the fast attack must not be used
    let mut m = make(&with(&[("attack_ms", 0.05), ("release_ms", 100.0)]));
    let closed = gains(&mut m, 1e-3, 60_000, K::Own)[59_999];
    let g = gains(&mut m, 0.5, 10_000, K::Lost);
    assert!(g[0] > closed && g[0] < lin(-39.0), "starts closed and already moves: {}", db(g[0]));
    // The slew rises 1 / 4800 per sample, so from closed (gain 0.01) it is open after ceil(0.99 * 4800) samples.
    let open_at = g.iter().position(|&x| x == 1.0).unwrap() + 1;
    let expected = ((1.0 - f64::from(closed)) * 4800.0).ceil() as usize;
    assert!(open_at + 1 >= expected && open_at <= expected + 1, "fully open after {open_at} samples, expected {expected}");
    let step = 1.0 / 4800.0;
    assert!(g[..open_at - 1].windows(2).all(|w| ((w[1] - w[0]) - step).abs() < 1e-5), "a linear ramp in gain");
    assert!(g[open_at - 1..].iter().all(|&x| x == 1.0), "and stays open");
    // the key comes back quiet: it closes again, with no step
    let g = gains(&mut m, 1e-3, 60_000, K::Own);
    assert!(std::iter::once(1.0).chain(g.iter().copied()).collect::<Vec<_>>().windows(2).all(|w| (w[1] - w[0]).abs() < 0.002));
    // and a loud key opens it with the attack time again (0.05 ms: 2 samples)
    let g = gains(&mut m, 0.5, 100, K::Own);
    assert!(g[0] < 1.0 && g[1] == 1.0, "attack ramp again: {} {}", g[0], g[1]);
}

#[test]
fn parameter_moves_on_a_full_scale_sine_make_no_click() {
    // Mono and every stereo mode; R is the same sine a quarter period later, so M and S are both present.
    for (channels, stereo) in [(1, StereoMode::Linked), (2, StereoMode::Linked), (2, StereoMode::DualMono), (2, StereoMode::MidSide)] {
        let mut m = prepared_in(Gate::new(), channels, stereo, &with(&[("threshold_db", -80.0), ("attack_ms", 5.0), ("release_ms", 5.0)]));
        let mut out = [Vec::new(), Vec::new()];
        let mut quietest = f32::MAX;
        // Threshold, hysteresis and mode flip every 40 blocks, so the 25 ms detector can let the gate close; the rest
        // flip every block.
        for block in 0..400usize {
            let hi = block % 2 == 0;
            let open = (block / 40) % 2 == 0;
            m.set_param(0, if open { -80.0 } else { 0.0 });
            m.set_param(1, if open { 0.0 } else { 0.5 });
            m.set_param(2, if hi { 0.0 } else { 90.0 });
            m.set_param(3, if hi { 5.0 } else { 20.0 });
            m.set_param(4, if hi { 0.0 } else { 100.0 });
            m.set_param(5, if hi { 5.0 } else { 50.0 });
            m.set_param(6, (((block + 20) / 40) % 3) as f32);
            m.set_param(7, if hi { 1.0 } else { 10.0 });
            m.set_param(8, if hi { 0.0 } else { 24.0 });
            m.set_param(9, if hi { 20.0 } else { 5000.0 });
            m.set_param(10, if (block / 7) % 2 == 0 { 0.0 } else { 48.0 });
            m.set_param(11, if hi { 200.0 } else { 20000.0 });
            m.set_param(12, if (block / 9) % 2 == 0 { 48.0 } else { 0.0 });
            m.set_param(13, if hi { 0.0 } else { 100.0 });
            m.set_param(14, (block % 5) as f32);
            let mut left = sine(0.9, 1000.0, block * 128, 128);
            let mut right = sine(0.9, 1000.0, block * 128 + 12, 128);
            if channels == 2 {
                run_stereo(&mut m, &mut left, &mut right, K::Own);
            } else {
                run(&mut m, &mut left, K::Own);
                right.clear();
            }
            quietest = quietest.min(left.iter().chain(&right).fold(0.0f32, |a, x| a.max(x.abs())));
            out[0].extend(left);
            out[1].extend(right);
        }
        assert!(quietest < 0.8, "{channels} {stereo:?}: the gate really moved (quietest block peak {quietest})");
        // the sine alone steps 0.9 * 0.1306 = 0.1175 per sample at most
        for (c, channel) in out.iter().enumerate() {
            assert!(max_step(channel) < 0.17, "{channels} {stereo:?} channel {c}: largest step between samples was {}", max_step(channel));
        }
    }
}

#[test]
fn bad_input_recovers_to_finite_output_and_the_gate_still_works() {
    for key in [0, 1] {
        let mut m = make(&with(&[]));
        let mut bad = vec![0.5f32; 256];
        bad[3] = f32::NAN;
        bad[100] = f32::INFINITY;
        bad[101] = f32::NEG_INFINITY;
        let bad_key = bad.clone();
        if key == 0 {
            run(&mut m, &mut bad, K::Own);
        } else {
            run(&mut m, &mut bad, K::Ext(&bad_key));
        }
        let g = gains(&mut m, 0.5, 4800, K::Own);
        assert!(g.iter().all(|x| x.is_finite() && *x <= 1.0), "finite after bad input (key {key})");
        assert_eq!(g[4799], 1.0, "a loud signal still opens the gate (key {key})");
        m.reset();
        let g = gains(&mut m, 0.5, 4800, K::Own);
        assert!(g.iter().all(|x| x.is_finite()));
    }
}

#[test]
fn stereo_is_linked_on_the_louder_side_and_both_sides_get_one_gain() {
    let mut m = make_ch(&with(&[]), 2);
    let step = |m: &mut Gate, l: f32, r: f32, frames: usize| -> (Vec<f32>, Vec<f32>) {
        let mut left = vec![l; frames];
        let mut right = vec![r; frames];
        let mut io = BlockIo { left: &mut left, right: Some(&mut right), key: KeyInput::Own };
        m.process(&mut io);
        (left, right)
    };
    let (l, r) = step(&mut m, 1e-4, 0.5, 1000);
    assert_eq!(l[999], 1e-4, "the louder side opens both");
    assert_eq!(r[999], 0.5);
    let (l, r) = step(&mut m, 1e-3, 2e-3, 8000);
    let (gl, gr) = (l[7999] / 1e-3, r[7999] / 2e-3);
    assert!((gl - gr).abs() < 1e-6 && (db(gl) + 40.0).abs() < 0.05, "both closed by the same gain: {gl} {gr}");
    // a mono instance on the same signal closes to the same level
    let mut mono = make(&with(&[]));
    let g = gains(&mut mono, 2e-3, 8000, K::Own);
    assert!((g[7999] - gr).abs() < 1e-6);
}

#[test]
fn process_allocates_nothing_on_any_key_or_bad_input() {
    let mut gates: Vec<Gate> = vec![make(&with(&[]))];
    for stereo in ALL_STEREO_MODES {
        gates.push(prepared_in(Gate::new(), 2, stereo, &with(&[])));
    }
    let key = vec![0.3f32; 512];
    let mut a = vec![0.5f32; 512];
    let mut b = vec![0.25f32; 512];
    let mut nan = vec![f32::NAN; 512];
    let mut inf = vec![f32::INFINITY; 512];
    let values = [-1.0f32, 0.0, 1.0, 2.0, 3.5, 4.0, 48.0, 100.0, 5000.0, f32::NAN];
    let ops = heap_ops_during(|| {
        for round in 0..60 {
            for (n, m) in gates.iter_mut().enumerate() {
                let stereo = n > 0;
                for key_input in [KeyInput::Own, KeyInput::External(&key), KeyInput::Lost] {
                    let right = if stereo { Some(&mut b[..]) } else { None };
                    m.process(&mut BlockIo { left: &mut a, right, key: key_input });
                }
                let right = if stereo { Some(&mut inf[..]) } else { None };
                m.process(&mut BlockIo { left: &mut nan, right, key: KeyInput::Own });
                m.set_param(round % 15, values[round % values.len()]);
                m.set_param(6, (round % 3) as f32);
                m.set_param(14, (round % 5) as f32);
                let _ = m.meter();
                if round % 7 == 0 {
                    m.reset();
                }
                let _ = (m.param(0), m.latency_samples());
            }
        }
    });
    assert_eq!(ops, 0, "heap operations inside audio calls");
}

#[test]
fn a_loud_key_returning_in_the_middle_of_a_slow_lost_key_opening_opens_within_attack_plus_2_samples() {
    // Review reproducer: range 60, attack 1 ms, release 2000 ms, key lost for 100 ms, then a loud key.
    let mut m = make(&with(&[("range_db", 60.0), ("attack_ms", 1.0), ("release_ms", 2000.0)]));
    let closed = gains(&mut m, 1e-4, 4800, K::Own)[4799];
    assert!((db(closed) + 60.0).abs() < 0.05, "closed: {} dB", db(closed));
    let lost = gains(&mut m, 1e-4, 4800, K::Lost);
    assert!(lost[4799] > closed && lost[4799] < lin(-20.0), "partway up the slow lost-key opening: {} dB", db(lost[4799]));
    let back = gains(&mut m, 0.5, 4800, K::Own);
    let open_at = back.iter().position(|&x| x == 1.0).unwrap() + 1;
    assert!(open_at <= 48 + 2, "fully open {open_at} samples after the key returned, allowed 50");
    assert!(back[open_at - 1..].iter().all(|&x| x == 1.0));
}

#[test]
fn the_gate_is_closed_at_its_range_after_new_prepare_and_reset() {
    let quiet = 1e-4f32;
    let closed_at = |m: &mut Gate, range: f32, what: &str| {
        let g = gains(m, quiet, 100, K::Own);
        assert!((db(g[0]) + range).abs() < 0.01, "{what}: the first sample is {} dB, wanted -{range}", db(g[0]));
        assert!(g.iter().all(|&x| x == g[0]), "{what}: and stays there");
    };
    closed_at(&mut Gate::new(), 40.0, "new");
    let mut m = make(&with(&[("range_db", 60.0)]));
    closed_at(&mut m, 60.0, "prepare and load");
    gains(&mut m, 0.5, 4800, K::Own);
    m.reset();
    closed_at(&mut m, 60.0, "reset after open");
    m.set_param(2, 30.0);
    gains(&mut m, 0.5, 4800, K::Own);
    m.reset();
    closed_at(&mut m, 30.0, "reset takes the current range target");
    gains(&mut m, 0.5, 4800, K::Lost);
    m.reset();
    closed_at(&mut m, 30.0, "reset after a lost key");
    gains(&mut m, 0.5, 4800, K::Own);
    m.prepare(&wl_dsp::module::ProcessConfig { sample_rate: SR, max_block: 1024, channels: 1, stereo: wl_dsp::model::StereoMode::Linked }).unwrap();
    closed_at(&mut m, 30.0, "prepare again after open");
}

#[test]
fn bleed_after_a_reset_stays_at_least_range_down() {
    // Before the fix the gate restarted open and closed through a 2 s release, so bleed swelled after every reset.
    for release in [200.0f64, 2000.0] {
        let mut m = make(&with(&[("range_db", 40.0), ("release_ms", release)]));
        gains(&mut m, 0.5, 4800, K::Own);
        m.reset();
        let bleed = gains(&mut m, lin(-60.0), 48_000, K::Own);
        let loudest = bleed.iter().fold(0.0f32, |a, &x| a.max(x));
        assert!(db(loudest) <= -(40.0 - 0.01), "release {release} ms: bleed reached {} dB", db(loudest));
    }
}
// ---------------------------------------------------------------------------------------------------------------
// SOTA pass (2026-11-24): modes, key filter, stereo modes, link, focus and meter.

/// Uniform noise in -amp..amp from a seed (xorshift), the same on every run.
fn noise(seed: u64, frames: usize, amp: f32) -> Vec<f32> {
    let mut state = seed;
    (0..frames)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            amp * ((state >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0)
        })
        .collect()
}

/// Quiet noise (-60 dB) with loud bursts (-10 dB) of 2400 samples every 9600, starting at offset.
fn bursts(seed: u64, frames: usize, offset: usize) -> Vec<f32> {
    let quiet = noise(seed, frames, lin(-60.0));
    let loud = noise(seed + 1, frames, lin(-10.0));
    (0..frames).map(|n| if (n + 9600 - offset % 9600) % 9600 < 2400 { loud[n] } else { quiet[n] }).collect()
}

/// The gate as it was before the SOTA pass (a verbatim copy of its audio logic), for the bit-exact legacy test.
mod legacy {
    use wl_dsp::gain_reduction::GainReduction;
    use wl_dsp::module::KeyInput;
    use wl_dsp::smooth::{SmoothKind, Smoother};
    use wl_dsp::window::SlidingMax;

    /// KeyInput::level as it was: the louder channel of the module's own audio, the external key's sample, or silence
    /// when the key is lost; a sample that is not finite counts as silence.
    fn key_level(key: &KeyInput, i: usize, left: &[f32], right: Option<&[f32]>) -> f32 {
        let magnitude = |x: f32| if x.is_finite() { x.abs() } else { 0.0 };
        match key {
            KeyInput::Own => magnitude(left[i]).max(right.and_then(|r| r.get(i)).map_or(0.0, |s| magnitude(*s))),
            KeyInput::External(k) => k.get(i).map_or(0.0, |s| magnitude(*s)),
            KeyInput::Lost => 0.0,
        }
    }

    /// smooth::db_to_gain (crate-private), the same formula.
    fn db_to_gain(db: f32) -> f32 {
        10f32.powf(db / 20.0)
    }

    const SR: u32 = 48_000;
    const MINS: [f32; 6] = [-80.0, 0.0, 0.0, 0.05, 0.0, 5.0];
    const MAXS: [f32; 6] = [0.0, 12.0, 90.0, 50.0, 2000.0, 4000.0];

    pub struct OldGate {
        values: [f32; 6],
        range: Smoother,
        reducer: GainReduction,
        detector: SlidingMax,
        open_level: f32,
        close_level: f32,
        hold_samples: u32,
        hold_left: u32,
        open: bool,
        key_lost: bool,
    }

    impl OldGate {
        /// Prepared at 48 kHz, then every value loaded (as load_state did).
        pub fn new(values: [f32; 6]) -> Self {
            let mut gate = Self {
                values: [-40.0, 4.0, 40.0, 1.0, 50.0, 200.0],
                range: Smoother::new(SmoothKind::Linear, 40.0),
                reducer: GainReduction::new(),
                detector: SlidingMax::new(1200),
                open_level: 0.0,
                close_level: 0.0,
                hold_samples: 0,
                hold_left: 0,
                open: false,
                key_lost: false,
            };
            gate.range.prepare(SR, 20.0);
            gate.reducer.prepare(SR);
            gate.derive();
            gate.apply_times();
            gate.reset();
            for (index, value) in values.into_iter().enumerate() {
                gate.store(index, value, true);
            }
            if !gate.open && !gate.key_lost {
                gate.reducer.reset_to(gate.range.target());
            }
            gate
        }

        fn derive(&mut self) {
            let threshold = self.values[0];
            self.open_level = db_to_gain(threshold);
            self.close_level = db_to_gain(threshold - self.values[1]);
            self.hold_samples = (self.values[4] * SR as f32 / 1000.0).round() as u32;
        }

        fn apply_times(&mut self) {
            self.reducer.set_times(self.values[5], self.values[5]);
            self.apply_open_slew();
        }

        fn apply_open_slew(&mut self) {
            let open_ms = if self.key_lost { self.values[5] } else { self.values[3] };
            self.reducer.set_open_ramp(Some(open_ms));
        }

        fn store(&mut self, index: usize, value: f32, snap: bool) {
            let value = value.clamp(MINS[index], MAXS[index]);
            self.values[index] = value;
            match index {
                2 => {
                    if snap {
                        self.range.snap(value);
                    } else {
                        self.range.set_target(value);
                    }
                }
                3 | 5 => self.apply_times(),
                _ => self.derive(),
            }
        }

        fn reset(&mut self) {
            self.range.snap(self.range.target());
            self.reducer.reset_to(self.range.target());
            self.detector.reset();
            self.open = false;
            self.hold_left = 0;
            if self.key_lost {
                self.key_lost = false;
                self.apply_open_slew();
            }
        }

        pub fn set_param(&mut self, index: usize, value: f32) {
            if index < 6 && value.is_finite() {
                self.store(index, value, false);
            }
        }

        pub fn process(&mut self, left: &mut [f32], mut right: Option<&mut [f32]>, key: KeyInput) {
            let lost = matches!(key, KeyInput::Lost);
            if lost != self.key_lost {
                self.key_lost = lost;
                self.apply_open_slew();
            }
            if lost {
                self.open = false;
                self.hold_left = 0;
            }
            for i in 0..left.len() {
                let level = key_level(&key, i, left, right.as_deref());
                let detected = self.detector.push(level);
                if detected >= self.open_level && !lost {
                    self.open = true;
                    self.hold_left = self.hold_samples;
                } else if self.open {
                    if detected >= self.close_level {
                        self.hold_left = self.hold_samples;
                    } else if self.hold_left > 0 {
                        self.hold_left -= 1;
                    } else {
                        self.open = false;
                    }
                }
                let range = self.range.next();
                let gain = self.reducer.next(if self.open { 0.0 } else { range }, lost);
                left[i] *= gain;
                if let Some(sample) = right.as_deref_mut().and_then(|r| r.get_mut(i)) {
                    *sample *= gain;
                }
            }
        }
    }
}

const NAMES: [&str; 6] = ["threshold_db", "hysteresis_db", "range_db", "attack_ms", "hold_ms", "release_ms"];

#[test]
fn legacy_defaults_are_bit_exact_with_the_old_gate() {
    let frames = 480 * 160;
    let tone = sine(lin(-34.0), 40.0, 0, frames);
    let music: Vec<f32> = bursts(3, frames, 0).iter().zip(&tone).enumerate().map(|(n, (b, t))| if n > frames / 2 { b + t } else { *b }).collect();
    let music_r = bursts(5, frames, 4800);
    let key = bursts(7, frames, 2400);
    let sets: [[f32; 6]; 2] = [[-40.0, 4.0, 40.0, 1.0, 50.0, 200.0], [-40.0, 4.0, 40.0, 1.0, 0.0, 5.0]];
    for values in sets {
        for channels in [1usize, 2] {
            let params: Vec<(&str, f64)> = NAMES.iter().zip(values).map(|(n, v)| (*n, f64::from(v))).collect();
            let mut new = make_ch(&params, channels);
            let mut old = legacy::OldGate::new(values);
            let (mut nl, mut nr, mut ol, mut or) = (music.clone(), music_r.clone(), music.clone(), music_r.clone());
            for block in 0..frames / 480 {
                let span = block * 480..(block + 1) * 480;
                // Own, then External, Lost, the own key returning, External again, Lost, External.
                let kind = match block {
                    0..=29 => 0,
                    30..=49 => 1,
                    50..=59 => 2,
                    60..=99 => 0,
                    100..=119 => 1,
                    120..=129 => 2,
                    _ => 1,
                };
                for (index, value) in [(70, 2, 60.0), (90, 3, 5.0), (110, 5, 50.0), (115, 0, -30.0), (140, 4, 20.0)]
                    .into_iter()
                    .filter(|(at, _, _)| *at == block)
                    .map(|(_, i, v)| (i, v))
                {
                    new.set_param(index, value);
                    old.set_param(index, value);
                }
                let k = match kind {
                    0 => KeyInput::Own,
                    1 => KeyInput::External(&key[span.clone()]),
                    _ => KeyInput::Lost,
                };
                let (right_new, right_old) = if channels == 2 {
                    (Some(&mut nr[span.clone()]), Some(&mut or[span.clone()]))
                } else {
                    (None, None)
                };
                new.process(&mut BlockIo { left: &mut nl[span.clone()], right: right_new, key: k });
                old.process(&mut ol[span.clone()], right_old, k);
            }
            let moved = nl.iter().zip(&music).filter(|(y, x)| (*y - *x).abs() > 1e-6).count();
            assert!(moved > frames / 10, "{values:?} {channels} ch: the gate really moved");
            for n in 0..frames {
                assert_eq!(nl[n].to_bits(), ol[n].to_bits(), "{values:?} {channels} ch: left sample {n}");
                if channels == 2 {
                    assert_eq!(nr[n].to_bits(), or[n].to_bits(), "{values:?} {channels} ch: right sample {n}");
                }
            }
        }
    }
}

/// The steady reduction in dB a mono instance applies to DC 1.0 under a DC external key at key_db.
fn steady_reduction(params: &[(&str, f64)], key_db: f32, frames: usize) -> f32 {
    let mut m = make(params);
    let key = vec![lin(key_db); frames];
    let g = gains(&mut m, 1.0, frames, K::Ext(&key));
    -db(g[frames - 1])
}

#[test]
fn expander_curve_and_knee() {
    let exp = [("mode", 1.0), ("threshold_db", -40.0), ("ratio", 2.0), ("knee_db", 0.0), ("range_db", 40.0)];
    let r = steady_reduction(&exp, -50.0, 96_000);
    assert!((r - 10.0).abs() <= 0.05, "T - 10 dB at ratio 2: {r} dB, wanted 10");
    let r = steady_reduction(&exp, -90.0, 96_000);
    assert!((r - 40.0).abs() <= 0.05, "T - 50 dB: {r} dB, wanted the range 40");
    let mut knee = exp.to_vec();
    knee[3].1 = 6.0;
    let r = steady_reduction(&knee, -40.0, 96_000);
    assert!((r - 0.75).abs() <= 0.05, "knee 6 at T: {r} dB, wanted 0.75");
    let r = steady_reduction(&exp, -30.0, 96_000);
    assert_eq!(r, 0.0, "above the threshold: no reduction");
}

#[test]
fn expander_opens_with_attack_and_closes_with_release() {
    let params = [("mode", 1.0), ("threshold_db", -40.0), ("ratio", 2.0), ("range_db", 40.0), ("attack_ms", 10.0), ("release_ms", 100.0), ("hold_ms", 0.0)];
    let mut m = make(&params);
    let below = vec![lin(-60.0); 96_000];
    let g = gains(&mut m, 1.0, 96_000, K::Ext(&below));
    assert!((-db(g[95_999]) - 20.0).abs() < 0.05, "settled at 20 dB: {}", -db(g[95_999]));
    // Toward less reduction (the key rises over the threshold): attack, from the first sample.
    let above = vec![lin(-30.0); 96_000];
    let g = gains(&mut m, 1.0, 96_000, K::Ext(&above));
    let n = g.iter().position(|&x| -db(x) <= 2.0).unwrap() + 1;
    assert!(n as f32 <= 2.31 * 480.0 + 2.0, "90% of the opening took {n} samples");
    assert_eq!(g[95_999], 1.0);
    // Toward more reduction: release, from the sample the 25 ms detector lets the level fall.
    let g = gains(&mut m, 1.0, 96_000, K::Ext(&below));
    assert!(g[..PEAK_HOLD - 1].iter().all(|&x| x == 1.0), "nothing moves while the detector holds the peak");
    let n = g.iter().position(|&x| -db(x) >= 18.0).unwrap() + 1 - (PEAK_HOLD - 1);
    assert!(n as f32 <= 2.31 * 4800.0 + 2.0, "90% of the closing took {n} samples");
}

#[test]
fn ducker_reduces_by_range_and_recovers_after_hold() {
    let params = [("mode", 2.0), ("threshold_db", -40.0), ("range_db", 20.0), ("attack_ms", 1.0), ("release_ms", 100.0), ("hold_ms", 50.0)];
    let mut m = make(&params);
    let quiet = vec![0.0f32; 96_000];
    assert_eq!(gains(&mut m, 1.0, 4800, K::Ext(&quiet))[4799], 1.0, "idle without a key");
    let key = vec![lin(-30.0); 96_000];
    let g = gains(&mut m, 1.0, 24_000, K::Ext(&key));
    let ducked = g[23_999];
    assert!((-db(ducked) - 20.0).abs() <= 0.05, "ducked by {} dB, wanted 20", -db(ducked));
    // The key stops: recovery starts after the 25 ms detector and the 50 ms hold.
    let g = gains(&mut m, 1.0, 96_000, K::Ext(&quiet));
    let start = g.iter().position(|&x| x > ducked).unwrap();
    assert!(start.abs_diff(1200 + 2400) <= 1, "recovery started at sample {start}");
    let n = g.iter().position(|&x| -db(x) <= 2.0).unwrap() + 1 - start;
    assert!(n as f32 <= 2.31 * 4800.0 + 2.0, "90% of the recovery took {n} samples");
    // Lost while ducking: back to exactly 1.0, never faster than one release step.
    gains(&mut m, 1.0, 24_000, K::Ext(&key));
    let g = gains(&mut m, 1.0, 96_000, K::Lost);
    assert_eq!(g[95_999], 1.0, "exactly unity after the key is lost");
    let step = 20.0 * (1.0 - (-1.0f32 / 4800.0).exp());
    let reductions: Vec<f32> = std::iter::once(20.0f32).chain(g.iter().map(|&x| -db(x))).collect();
    let largest = reductions.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(largest <= step * 1.01 + 1e-4, "largest step {largest} dB, one release step is {step} dB");
}

#[test]
fn the_key_filter_decides_which_bursts_open_the_gate() {
    // Kick bursts (60 Hz) and bleed bursts (3 kHz) at the same level, alternating, 50 ms each, 200 ms apart.
    let burst = 2400;
    let gap = 9600;
    let mut key = Vec::new();
    let mut kicks = Vec::new();
    let mut bleeds = Vec::new();
    for i in 0..8 {
        let start = key.len();
        let hz = if i % 2 == 0 { 60.0 } else { 3000.0 };
        key.extend(sine(0.5, hz, 0, burst));
        key.extend(std::iter::repeat_n(0.0, gap));
        if i % 2 == 0 { kicks.push(start) } else { bleeds.push(start) }
    }
    let base = [("threshold_db", -20.0), ("hold_ms", 0.0), ("release_ms", 5.0), ("attack_ms", 1.0)];
    for filtered in [true, false] {
        let mut params = base.to_vec();
        if filtered {
            params.extend([("sc_lp_hz", 150.0), ("sc_lp_slope", 24.0)]);
        }
        let mut m = make(&params);
        let _ = m.meter();
        let g = gains(&mut m, 1.0, key.len(), K::Ext(&key));
        let meter = m.meter();
        if filtered {
            for &k in &kicks {
                assert!(g[k..k + burst].contains(&1.0), "the kick burst at {k} opens the gate");
            }
            for &b in &bleeds {
                assert!(g[b..b + burst + 1200].iter().all(|&x| -db(x) > 39.9), "the bleed burst at {b} stays closed");
            }
            assert_eq!(meter.events, kicks.len() as u32, "one open per kick: {meter:?}");
        } else {
            assert_eq!(meter.events, (kicks.len() + bleeds.len()) as u32, "without the key filter the bleed opens it too: {meter:?}");
        }
    }
}

/// Mid and side of a stereo pair (f64, exact).
fn ms(l: &[f32], r: &[f32]) -> (Vec<f64>, Vec<f64>) {
    l.iter().zip(r).map(|(&a, &b)| ((f64::from(a) + f64::from(b)) / 2.0, (f64::from(a) - f64::from(b)) / 2.0)).unzip()
}

fn rms(x: &[f64]) -> f64 {
    (x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64).sqrt()
}

#[test]
fn mid_side_gates_each_part_and_partial_link_raises_the_floor() {
    let frames = 48_000;
    let mid = sine(lin(-30.0), 1000.0, 0, frames);
    let side = sine(lin(-50.0), 1300.0, 0, frames);
    for (link, want_side) in [(0.0, 40.0), (50.0, 20.0)] {
        let mut m = prepared_in(Gate::new(), 2, StereoMode::MidSide, &[("threshold_db", -40.0), ("range_db", 40.0), ("link_pct", link)]);
        let mut l: Vec<f32> = mid.iter().zip(&side).map(|(m, s)| m + s).collect();
        let mut r: Vec<f32> = mid.iter().zip(&side).map(|(m, s)| m - s).collect();
        let (m_in, s_in) = ms(&l, &r);
        run_stereo(&mut m, &mut l, &mut r, K::Own);
        let (m_out, s_out) = ms(&l, &r);
        let tail = 24_000..frames;
        let side_db = -20.0 * (rms(&s_out[tail.clone()]) / rms(&s_in[tail.clone()])).log10();
        let mid_db = -20.0 * (rms(&m_out[tail.clone()]) / rms(&m_in[tail.clone()])).log10();
        assert!((side_db - want_side).abs() <= 0.5, "link {link}: S down {side_db} dB, wanted {want_side}");
        assert!(mid_db.abs() <= 0.1, "link {link}: M changed by {mid_db} dB");
        let meter = m.meter();
        assert_eq!((meter.components, meter.state), (2, [2, 0]), "link {link}: M open, S closed: {meter:?}");
        assert!((meter.gr_now_db[1] - want_side as f32).abs() <= 0.5, "link {link}: {meter:?}");
    }
}

#[test]
fn dual_mono_link_100_is_linked_and_link_0_is_two_mono_gates() {
    let frames = 96_000;
    let left = bursts(11, frames, 0);
    let right = bursts(13, frames, 4800);
    let params = with(&[("hold_ms", 20.0), ("release_ms", 50.0)]);
    let run_in = |stereo: StereoMode, link: f64| {
        let mut p = params.clone();
        p.push(("link_pct", link));
        let mut m = prepared_in(Gate::new(), 2, stereo, &p);
        let (mut l, mut r) = (left.clone(), right.clone());
        run_stereo(&mut m, &mut l, &mut r, K::Own);
        (l, r)
    };
    let linked = run_in(StereoMode::Linked, 100.0);
    let dual = run_in(StereoMode::DualMono, 100.0);
    let bits = |x: &[f32]| x.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&dual.0), bits(&linked.0), "link 100: L equals linked");
    assert_eq!(bits(&dual.1), bits(&linked.1), "link 100: R equals linked");
    let dual = run_in(StereoMode::DualMono, 0.0);
    let (mut l, mut r) = (left.clone(), right.clone());
    run(&mut make(&params), &mut l, K::Own);
    run(&mut make(&params), &mut r, K::Own);
    assert_eq!(bits(&dual.0), bits(&l), "link 0: L equals a mono gate on L");
    assert_eq!(bits(&dual.1), bits(&r), "link 0: R equals a mono gate on R");
    assert_ne!(bits(&l), bits(&linked.0), "the two cases differ on this signal");
}

#[test]
fn focus_mid_and_mid_to_side_touch_only_their_part() {
    let frames = 96_000;
    // Mid focus with an external key: S passes untouched while M is gated.
    let left = noise(21, frames, 0.5);
    let right = noise(22, frames, 0.5);
    let key = bursts(23, frames, 0);
    let mut m = prepared_in(Gate::new(), 2, StereoMode::MidSide, &with(&[("ms_focus", 1.0)]));
    let (mut l, mut r) = (left.clone(), right.clone());
    run_stereo(&mut m, &mut l, &mut r, K::Ext(&key));
    let (m_in, s_in) = ms(&left, &right);
    let (m_out, s_out) = ms(&l, &r);
    for n in 0..frames {
        let bound = 2e-7 * f64::from(left[n].abs().max(right[n].abs()));
        assert!((s_out[n] - s_in[n]).abs() <= bound, "S moved at sample {n}: {} vs {}", s_out[n], s_in[n]);
    }
    assert!(m_out.iter().zip(&m_in).any(|(o, i)| (o - i).abs() > 1e-3), "M was gated");
    // Mid-to-side: a pure-M burst decides, only S is gated.
    let side = noise(24, frames, lin(-50.0));
    let mid = bursts(25, frames, 0);
    let left: Vec<f32> = mid.iter().zip(&side).map(|(m, s)| m + s).collect();
    let right: Vec<f32> = mid.iter().zip(&side).map(|(m, s)| m - s).collect();
    let (m_in, s_in) = ms(&left, &right);
    let mut m = prepared_in(Gate::new(), 2, StereoMode::MidSide, &with(&[("ms_focus", 3.0)]));
    let (mut l, mut r) = (left.clone(), right.clone());
    run_stereo(&mut m, &mut l, &mut r, K::Own);
    let (m_out, s_out) = ms(&l, &r);
    for n in 0..frames {
        let bound = 2e-7 * f64::from(left[n].abs().max(right[n].abs()));
        assert!((m_out[n] - m_in[n]).abs() <= bound, "M moved at sample {n}: {} vs {}", m_out[n], m_in[n]);
    }
    // In a burst (9600..12000) S is open; well after it (from 9600 + 2400 + 1200 + 1200) S is down the range.
    let open_db = 20.0 * (rms(&s_out[10_000..12_000]) / rms(&s_in[10_000..12_000])).log10();
    let closed_db = 20.0 * (rms(&s_out[16_000..19_000]) / rms(&s_in[16_000..19_000])).log10();
    assert!(open_db.abs() < 0.1, "S open in an M burst: {open_db} dB");
    assert!((closed_db + 40.0).abs() < 0.5, "S closed between M bursts: {closed_db} dB");
}

#[test]
fn a_mode_switch_never_steps() {
    let quiet = vec![1e-4f32; 128];
    let key_of = |kind: usize| match kind {
        0 => KeyInput::Own,
        1 => KeyInput::External(&quiet),
        _ => KeyInput::Lost,
    };
    let params = [("threshold_db", -20.0), ("attack_ms", 5.0), ("release_ms", 50.0)];
    for kind in 0..3 {
        let mut m = make(&params);
        let mut out = Vec::new();
        for block in 0..600usize {
            m.set_param(6, ((block / 25) % 3) as f32);
            let mut audio = sine(0.9, 1000.0, block * 128, 128);
            m.process(&mut BlockIo { left: &mut audio, right: None, key: key_of(kind) });
            out.extend_from_slice(&audio);
        }
        assert!(max_step(&out) < 0.17, "key kind {kind}: largest step between samples was {}", max_step(&out));
        if kind < 2 {
            let quietest = out.chunks(128).map(|b| b.iter().fold(0.0f32, |a, x| a.max(x.abs()))).fold(f32::MAX, f32::min);
            assert!(quietest < 0.5, "key kind {kind}: the mode switches moved the gain (quietest block peak {quietest})");
        }
        // Allocation-free: the same switches again.
        let mut audio = sine(0.9, 1000.0, 0, 128);
        let ops = heap_ops_during(|| {
            for block in 0..300usize {
                m.set_param(6, (block % 3) as f32);
                m.process(&mut BlockIo { left: &mut audio, right: None, key: key_of(kind) });
            }
        });
        assert_eq!(ops, 0, "key kind {kind}: heap operations inside audio calls");
    }
}

/// The output-to-input energy ratio in dB over the 480 samples ending at each n (from n = 479).
fn energy_ratio_db(input: &[f32], output: &[f32]) -> Vec<f64> {
    let mut sum_in = 0.0f64;
    let mut sum_out = 0.0f64;
    let mut r = vec![0.0; input.len()];
    for n in 0..input.len() {
        sum_in += f64::from(input[n]).powi(2);
        sum_out += f64::from(output[n]).powi(2);
        if n >= 480 {
            sum_in -= f64::from(input[n - 480]).powi(2);
            sum_out -= f64::from(output[n - 480]).powi(2);
        }
        r[n] = 10.0 * (sum_out.max(1e-30) / sum_in.max(1e-30)).log10();
    }
    r
}

#[test]
fn an_ms_focus_step_never_steps_on_left_or_right() {
    // Near full-scale stereo noise (peaks 0.99; xorshift's first samples are at -amp) below a 0 dB threshold: the
    // gate is closed at 20 dB.
    let frames = 96_000;
    let change = 48_000;
    let left = noise(31, frames, 0.99);
    let right = noise(32, frames, 0.99);
    let mut worst = 0.0f64;
    let mut moved = 0.0f64;
    for from in 0..5 {
        for to in 0..5 {
            if from == to {
                continue;
            }
            let mut m = prepared_in(Gate::new(), 2, StereoMode::MidSide, &[("threshold_db", 0.0), ("range_db", 20.0), ("ms_focus", f64::from(from))]);
            let (mut l, mut r) = (left.clone(), right.clone());
            run_stereo(&mut m, &mut l[..change], &mut r[..change], K::Own);
            m.set_param(14, to as f32);
            run_stereo(&mut m, &mut l[change..], &mut r[change..], K::Own);
            for (input, output, side) in [(&left, &l, "L"), (&right, &r, "R")] {
                let ratio = energy_ratio_db(input, output);
                let jump = (change - 480..frames - 48).map(|n| (ratio[n + 48] - ratio[n]).abs()).fold(0.0f64, f64::max);
                moved = moved.max((ratio[frames - 1] - ratio[change - 1]).abs());
                worst = worst.max(jump);
                assert!(jump <= 1.7, "focus {from} -> {to}, {side}: |r(n + 48) - r(n)| reached {jump:.3} dB");
            }
        }
    }
    assert!(moved > 10.0, "the focus changes moved the level (largest change {moved:.2} dB)");
    eprintln!("an_ms_focus_step_never_steps_on_left_or_right: worst {worst:.3} dB");
}

#[test]
fn mono_ignores_link() {
    let audio = bursts(41, 96_000, 0);
    let out = |link: f64| {
        let mut m = make(&with(&[("link_pct", link), ("ms_focus", 2.0), ("hold_ms", 20.0)]));
        let mut a = audio.clone();
        run(&mut m, &mut a, K::Own);
        a.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
    };
    assert_eq!(out(0.0), out(100.0));
}

#[test]
fn meter_reports_reduction_state_and_opens() {
    let mut m = make(&with(&[]));
    assert_eq!(m.meter(), ModuleMeter::NONE, "nothing processed yet");
    gains(&mut m, 1e-4, 4800, K::Own);
    gains(&mut m, 0.5, 4800, K::Own);
    let meter = m.meter();
    assert_eq!((meter.components, meter.events, meter.state), (1, 1, [2, 0]), "{meter:?}");
    assert!((meter.gr_max_db[0] - 40.0).abs() <= 0.05, "the closed start: {meter:?}");
    assert_eq!(meter.gr_now_db, [0.0, 0.0], "{meter:?}");
    assert!((meter.level - 0.5).abs() < 1e-6, "{meter:?}");
    let again = m.meter();
    assert_eq!((again.events, again.gr_max_db, again.level), (0, again.gr_now_db, 0.0), "a new span: {again:?}");
    // Holding, then closed again.
    let mut m = make(&with(&[("hold_ms", 100.0)]));
    gains(&mut m, 0.5, 4800, K::Own);
    gains(&mut m, 1e-4, 2400, K::Own);
    assert_eq!(m.meter().state, [1, 0], "holding");
    gains(&mut m, 1e-4, 9600, K::Own);
    let meter = m.meter();
    assert_eq!((meter.state, meter.events), ([0, 0], 0), "{meter:?}");
    assert!(meter.gr_now_db[0] > 39.0, "{meter:?}");
}

// ---------------------------------------------------------------------------------------------------------------
// Settle and state transfer (2026-11-25): S2 and A1 to A4 of dsp/CONTRACT.md, Tests of the 2026-11-25 change.

#[test]
fn gate_settle_values() {
    for (params, want) in [
        (vec![("mode", 0.0), ("attack_ms", 50.0)], 2402u32),
        (vec![], 50),
        (vec![("mode", 1.0), ("attack_ms", 10.0), ("release_ms", 200.0)], 6634),
        (vec![("mode", 2.0), ("attack_ms", 10.0), ("release_ms", 200.0)], 6634),
        (vec![("mode", 0.0), ("attack_ms", 50.0), ("sc_hp_hz", 80.0), ("sc_hp_slope", 24.0)], 3550),
    ] {
        let m = make(&params);
        assert_eq!(m.settle_samples(), want, "{params:?}");
    }
    // It reads targets: a set_param counts before any sample runs.
    let mut m = make(&[]);
    m.set_param(3, 50.0);
    assert_eq!(m.settle_samples(), 2402);
}

/// A module of another type that still downcasts (as_any Some), for A2.
struct Other;
impl Module for Other {
    fn prepare(&mut self, _config: &wl_dsp::module::ProcessConfig) -> Result<(), wl_dsp::error::DspError> {
        Ok(())
    }
    fn latency_samples(&self) -> u32 {
        0
    }
    fn reset(&mut self) {}
    fn params(&self) -> &'static [wl_dsp::module::ParamInfo] {
        &[]
    }
    fn set_param(&mut self, _index: usize, _value: f32) {}
    fn param(&self, _index: usize) -> f32 {
        0.0
    }
    fn process(&mut self, _io: &mut BlockIo<'_>) {}
    fn load_state(&mut self, _state: &ParamMap) -> Result<(), wl_dsp::error::DspError> {
        Ok(())
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

/// Params for the adoption tests: an active gate with hold, a key high-pass on, partial link.
fn adopt_params(mode: f64) -> Vec<(&'static str, f64)> {
    vec![
        ("threshold_db", -30.0),
        ("hysteresis_db", 4.0),
        ("range_db", 40.0),
        ("attack_ms", 1.0),
        ("hold_ms", 20.0),
        ("release_ms", 100.0),
        ("mode", mode),
        ("ratio", 3.0),
        ("knee_db", 6.0),
        ("sc_hp_hz", 100.0),
        ("sc_hp_slope", 12.0),
        ("link_pct", 50.0),
    ]
}

/// Three seconds of stereo input (left, right) and an external key, all seeded noise with bursts.
fn adopt_input() -> (Vec<f32>, Vec<f32>, Vec<f32>) {
    (bursts(11, 144_000, 0), bursts(23, 144_000, 3000), bursts(37, 144_000, 5000))
}

fn key_of<'a>(name: &str, key: &'a [f32]) -> K<'a> {
    match name {
        "own" => K::Own,
        "external" => K::Ext(key),
        _ => K::Lost,
    }
}

/// Runs frames from..to of the input through m; returns both channels.
fn run_span(m: &mut Gate, input: &(Vec<f32>, Vec<f32>, Vec<f32>), key: &str, from: usize, to: usize) -> (Vec<f32>, Vec<f32>) {
    let mut l = input.0[from..to].to_vec();
    let mut r = input.1[from..to].to_vec();
    run_stereo(m, &mut l, &mut r, key_of(key, &input.2[from..to]));
    (l, r)
}

fn bits(x: &[f32]) -> Vec<u32> {
    x.iter().map(|v| v.to_bits()).collect()
}

#[test]
fn gate_adopt_bit_exact() {
    let input = adopt_input();
    for stereo in ALL_STEREO_MODES {
        for key in ["own", "external", "lost"] {
            for mode in [0.0, 1.0, 2.0] {
                let what = format!("{stereo:?} key {key} mode {mode}");
                let params = adopt_params(mode);
                let mut a = prepared_in(Gate::new(), 2, stereo, &params);
                let mut b = prepared_in(Gate::new(), 2, stereo, &params);
                run_span(&mut a, &input, key, 0, 96_000);
                assert!(b.adopt_state(&a), "{what}: adopt_state");
                let _ = (a.meter(), b.meter());
                let (al, ar) = run_span(&mut a, &input, key, 96_000, 144_000);
                let (bl, br) = run_span(&mut b, &input, key, 96_000, 144_000);
                assert!(bits(&al) == bits(&bl) && bits(&ar) == bits(&br), "{what}: output after adopt");
                assert_eq!(a.meter(), b.meter(), "{what}: meter after adopt");
            }
        }
    }
}

/// b's next second equals a fresh instance's (prepared as b was, after the same setup) bit for bit, and so does its meter.
fn assert_unchanged(b: &mut Gate, fresh: &mut Gate, input: &(Vec<f32>, Vec<f32>, Vec<f32>), what: &str) {
    let (bl, br) = run_span(b, input, "own", 96_000, 144_000);
    let (fl, fr) = run_span(fresh, input, "own", 96_000, 144_000);
    assert!(bits(&bl) == bits(&fl) && bits(&br) == bits(&fr), "{what}: b changed");
    assert_eq!(b.meter(), fresh.meter(), "{what}: b's meter changed");
}

#[test]
fn gate_adopt_other_type_refused() {
    let input = adopt_input();
    let params = adopt_params(0.0);
    let mut trim = prepared(wl_dsp::modules::trim::Trim::new(), 2, &[]);
    let mut l = input.0[..4800].to_vec();
    let mut r = input.1[..4800].to_vec();
    run_stereo(&mut trim, &mut l, &mut r, K::Own);
    let other = Other;
    for (from, name) in [(&trim as &dyn Module, "trim"), (&other as &dyn Module, "a type that downcasts")] {
        let mut b = prepared_in(Gate::new(), 2, StereoMode::DualMono, &params);
        let mut fresh = prepared_in(Gate::new(), 2, StereoMode::DualMono, &params);
        assert!(!b.adopt_state(from), "{name}: refused");
        assert_unchanged(&mut b, &mut fresh, &input, name);
    }
}

#[test]
fn gate_adopt_refused_during_key_filter_change() {
    let input = adopt_input();
    let params = adopt_params(0.0);
    // from runs a slope change: wanted but not started, then warming up, then fading.
    for (frames, stage) in [(0usize, "wanted, not started"), (64, "warm-up"), (4864, "fade")] {
        let mut a = prepared_in(Gate::new(), 2, StereoMode::Linked, &params);
        run_span(&mut a, &input, "own", 0, 96_000 - frames);
        a.set_param(10, 24.0);
        if frames > 0 {
            run_span(&mut a, &input, "own", 96_000 - frames, 96_000);
        }
        let mut b = prepared_in(Gate::new(), 2, StereoMode::Linked, &params);
        let mut fresh = prepared_in(Gate::new(), 2, StereoMode::Linked, &params);
        assert!(!b.adopt_state(&a), "from in a key slope change ({stage}): refused");
        assert_unchanged(&mut b, &mut fresh, &input, stage);
    }
    // self runs the change: refused, b goes on as it would have.
    let mut a = prepared_in(Gate::new(), 2, StereoMode::Linked, &params);
    run_span(&mut a, &input, "own", 0, 96_000);
    let mut b = prepared_in(Gate::new(), 2, StereoMode::Linked, &params);
    let mut fresh = prepared_in(Gate::new(), 2, StereoMode::Linked, &params);
    for m in [&mut b, &mut fresh] {
        m.set_param(12, 12.0);
    }
    assert!(!b.adopt_state(&a), "self wants a key slope change: refused");
    assert_unchanged(&mut b, &mut fresh, &input, "self in a change");
    // Once from's change has finished, a pair with the new slope adopts.
    let mut a = prepared_in(Gate::new(), 2, StereoMode::Linked, &params);
    run_span(&mut a, &input, "own", 0, 48_000);
    a.set_param(10, 24.0);
    run_span(&mut a, &input, "own", 48_000, 96_000);
    let mut c = prepared_in(Gate::new(), 2, StereoMode::Linked, &params);
    load(&mut c, &[("sc_hp_slope", 24.0)]);
    assert!(c.adopt_state(&a), "change finished: adopted");
}

#[test]
fn gate_adopt_refused_while_key_corner_moves() {
    let input = adopt_input();
    let params = adopt_params(1.0);
    let mut a = prepared_in(Gate::new(), 2, StereoMode::MidSide, &params);
    run_span(&mut a, &input, "own", 0, 95_936);
    a.set_param(9, 400.0);
    run_span(&mut a, &input, "own", 95_936, 96_000);
    let mut b = prepared_in(Gate::new(), 2, StereoMode::MidSide, &params);
    let mut fresh = prepared_in(Gate::new(), 2, StereoMode::MidSide, &params);
    assert!(!b.adopt_state(&a), "from's key corner still moving: refused");
    assert_unchanged(&mut b, &mut fresh, &input, "corner moving");
    // Once the corner has arrived, the same pair adopts.
    run_span(&mut a, &input, "own", 0, 48_000);
    let mut c = prepared_in(Gate::new(), 2, StereoMode::MidSide, &params);
    c.set_param(9, 400.0);
    c.reset();
    assert!(c.adopt_state(&a), "corner settled: adopted");
}

#[test]
fn gate_adopt_allocation_free() {
    let input = adopt_input();
    let mut pairs = Vec::new();
    for stereo in ALL_STEREO_MODES {
        for mode in [0.0, 1.0, 2.0] {
            let params = adopt_params(mode);
            let mut a = prepared_in(Gate::new(), 2, stereo, &params);
            run_span(&mut a, &input, "own", 0, 9600);
            pairs.push((a, prepared_in(Gate::new(), 2, stereo, &params)));
        }
    }
    let mut moving = prepared_in(Gate::new(), 2, StereoMode::Linked, &adopt_params(0.0));
    moving.set_param(10, 48.0);
    let mut b = Gate::new();
    let trim = wl_dsp::modules::trim::Trim::new();
    let mut results = Vec::with_capacity(pairs.len() + 2);
    let ops = heap_ops_during(|| {
        for (a, b) in &mut pairs {
            results.push(b.adopt_state(a));
        }
        results.push(b.adopt_state(&moving));
        results.push(b.adopt_state(&trim));
    });
    assert_eq!(ops, 0, "heap operations inside adopt_state");
    assert!(results[..pairs.len()].iter().all(|&ok| ok), "every settled pair adopts");
    assert!(!results[pairs.len()] && !results[pairs.len() + 1], "the refusals refuse");
}
