//! Every built-in module type against the shared Module rules (dsp/CONTRACT.md: Real-time rules, Module::reset rule,
//! Phase 2 modules), looping over register_builtin so a new type is covered the day it is registered.
use wl_dsp::error::DspError;
use wl_dsp::model::{ParamMap, ParamValue, StereoMode};
use wl_dsp::module::{BlockIo, KeyInput, Module, ModuleMeter, ProcessConfig, Registry, Scale};
use wl_dsp::modules::register_builtin;

mod common;
use common::{SR, heap_ops_during, numbers};

fn registry() -> Registry {
    let mut registry = Registry::new();
    register_builtin(&mut registry);
    registry
}

fn type_ids(registry: &Registry) -> Vec<String> {
    registry.type_ids().map(str::to_string).collect()
}

fn fresh(registry: &Registry, type_id: &str, channels: usize) -> Box<dyn Module> {
    let mut m = registry.create(type_id).unwrap();
    m.prepare(&ProcessConfig { sample_rate: SR, max_block: 1024, channels, stereo: StereoMode::Linked }).unwrap();
    m
}

/// A value of each param that is in range and not its default; a step for a discrete param.
fn off_default(m: &dyn Module) -> ParamMap {
    let mut state = ParamMap::new();
    for (index, info) in m.params().iter().enumerate() {
        let steps = m.param_steps(index);
        let value = match steps.iter().copied().find(|s| *s != info.default) {
            Some(step) => step,
            None => info.min + 0.375 * (info.max - info.min),
        };
        state.insert(info.name.to_string(), ParamValue::Number(f64::from(value)));
    }
    state
}

/// Every param at its min (high false) or max (high true).
fn extremes(m: &dyn Module, high: bool) -> ParamMap {
    m.params()
        .iter()
        .map(|info| (info.name.to_string(), ParamValue::Number(f64::from(if high { info.max } else { info.min }))))
        .collect()
}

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

/// Stereo or mono, in blocks of 256, with the module's own key.
fn run(m: &mut dyn Module, left: &mut [f32], right: Option<&mut [f32]>) {
    match right {
        Some(right) => {
            for (l, r) in left.chunks_mut(256).zip(right.chunks_mut(256)) {
                m.process(&mut BlockIo { left: l, right: Some(r), key: KeyInput::Own });
            }
        }
        None => {
            for l in left.chunks_mut(256) {
                m.process(&mut BlockIo { left: l, right: None, key: KeyInput::Own });
            }
        }
    }
}

#[test]
fn prepare_refuses_a_bad_config_naming_the_module_for_every_type() {
    let registry = registry();
    for type_id in type_ids(&registry) {
        for (sample_rate, max_block, channels) in [(0, 64, 1), (SR, 0, 1), (SR, 1025, 1), (SR, 64, 0), (SR, 64, 3)] {
            let mut m = registry.create(&type_id).unwrap();
            let err = m.prepare(&ProcessConfig { sample_rate, max_block, channels, stereo: StereoMode::Linked }).expect_err(&type_id);
            assert!(
                matches!(&err, DspError::ModulePrepareFailed { module, .. } if *module == type_id),
                "{type_id} ({sample_rate}, {max_block}, {channels}): {err:?}"
            );
        }
    }
}

#[test]
fn load_state_refuses_a_bad_entry_and_changes_nothing_for_every_type() {
    let registry = registry();
    for type_id in type_ids(&registry) {
        let mut m = fresh(&registry, &type_id, 2);
        m.load_state(&off_default(m.as_ref())).unwrap();
        let before = m.save_state();
        let first = m.params()[0];
        let moved = ParamValue::Number(f64::from(first.default));
        let bad_entries: [(&str, ParamValue); 5] = [
            ("no_such_param", ParamValue::Number(1.0)),
            (first.name, ParamValue::Number(f64::NAN)),
            (first.name, ParamValue::Number(1e300)),
            (first.name, ParamValue::Flag(true)),
            (first.name, ParamValue::Text("x".to_string())),
        ];
        for (name, value) in bad_entries {
            // A good entry rides along, so a partial apply would show.
            let mut state = ParamMap::new();
            for info in m.params().iter().skip(1) {
                state.insert(info.name.to_string(), ParamValue::Number(f64::from(info.default)));
            }
            state.insert(first.name.to_string(), moved.clone());
            state.insert(name.to_string(), value.clone());
            assert!(m.load_state(&state).is_err(), "{type_id}: {name} = {value:?} must be refused");
            assert_eq!(m.save_state(), before, "{type_id}: {name} = {value:?} changed something");
        }
    }
}

#[test]
fn save_and_load_round_trip_every_param_exactly_for_every_type() {
    let registry = registry();
    for type_id in type_ids(&registry) {
        let mut m = fresh(&registry, &type_id, 2);
        let wanted = off_default(m.as_ref());
        m.load_state(&wanted).unwrap();
        let saved = m.save_state();
        assert_eq!(saved, wanted, "{type_id}: save_state gives back what was loaded");
        let mut other = fresh(&registry, &type_id, 1);
        other.load_state(&saved).unwrap();
        assert_eq!(other.save_state(), saved, "{type_id}: a second module loads the same state");
        let mut by_param = fresh(&registry, &type_id, 1);
        for (index, info) in m.params().iter().enumerate() {
            let ParamValue::Number(value) = saved[info.name] else { unreachable!() };
            by_param.set_param(index, value as f32);
        }
        assert_eq!(by_param.save_state(), saved, "{type_id}: set_param stores the same values");
    }
}

#[test]
fn non_finite_input_gives_finite_output_after_reset_for_every_type() {
    let registry = registry();
    let poison = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, -f32::MAX, 1e30, -f32::NAN, 0.0];
    for type_id in type_ids(&registry) {
        for channels in [1usize, 2] {
            for high in [false, true] {
                let mut m = fresh(&registry, &type_id, channels);
                m.load_state(&extremes(m.as_ref(), high)).unwrap();
                let mut left: Vec<f32> = (0..2048).map(|i| poison[i % poison.len()]).collect();
                let mut right: Vec<f32> = (0..2048).map(|i| poison[(i + 3) % poison.len()]).collect();
                run(m.as_mut(), &mut left, (channels == 2).then_some(right.as_mut_slice()));
                m.reset();
                let mut left = noise(1, 9600, 0.5);
                let mut right = noise(2, 9600, 0.5);
                run(m.as_mut(), &mut left, (channels == 2).then_some(right.as_mut_slice()));
                let finite = left.iter().chain(if channels == 2 { right.iter() } else { [].iter() }).all(|s| s.is_finite());
                assert!(finite, "{type_id}, {channels} channel(s), params at {}", if high { "max" } else { "min" });
            }
        }
    }
}

#[test]
fn process_set_param_and_reset_allocate_nothing_for_every_type() {
    let registry = registry();
    for type_id in type_ids(&registry) {
        let mut mono = fresh(&registry, &type_id, 1);
        let mut stereo = fresh(&registry, &type_id, 2);
        let mut left = noise(3, 1024, 1.0);
        let mut right = noise(4, 1024, 1.0);
        let key = noise(5, 1024, 0.5);
        let params: Vec<_> = mono.params().to_vec();
        let ops = heap_ops_during(|| {
            for round in 0..60usize {
                for (index, info) in params.iter().enumerate() {
                    let value = if (round + index) % 2 == 0 { info.max } else { info.min };
                    mono.set_param(index, value);
                    stereo.set_param(index, value);
                }
                let frames = 1 + (round * 97) % 1024;
                let key_input = match round % 3 {
                    0 => KeyInput::Own,
                    1 => KeyInput::External(&key[..frames]),
                    _ => KeyInput::Lost,
                };
                mono.process(&mut BlockIo { left: &mut left[..frames], right: None, key: key_input });
                stereo.process(&mut BlockIo { left: &mut left[..frames], right: Some(&mut right[..frames]), key: key_input });
                if round % 10 == 9 {
                    left[0] = f32::NAN;
                    mono.reset();
                    stereo.reset();
                }
                let _ = (mono.param(0), stereo.latency_samples());
            }
        });
        assert_eq!(ops, 0, "{type_id}: heap operations inside audio calls");
    }
}

/// Params that make each type do real work, where its defaults pass audio untouched.
fn working_params(type_id: &str) -> ParamMap {
    match type_id {
        "eq" => numbers(&[("b1_on", 1.0), ("b1_gain_db", 12.0), ("b3_on", 1.0), ("b3_type", 2.0), ("b3_gain_db", -9.0)]),
        "cut" => numbers(&[("hp_slope", 24.0), ("hp_hz", 200.0), ("lp_slope", 12.0), ("lp_hz", 5000.0)]),
        "gate" => numbers(&[("range_db", 60.0), ("threshold_db", -30.0)]),
        "compressor" => numbers(&[("threshold_db", -30.0), ("ratio", 8.0)]),
        "limiter" => numbers(&[("ceiling_db", -6.0)]),
        "gain" | "trim" => numbers(&[("gain_db", -6.0)]),
        _ => ParamMap::new(),
    }
}

/// Quiet noise (under the gate's threshold), then loud noise (over every threshold and ceiling).
fn probe() -> (Vec<f32>, Vec<f32>) {
    let mut left = noise(7, 4800, 0.001);
    left.extend(noise(8, 4800, 1.5));
    let mut right = noise(9, 4800, 0.001);
    right.extend(noise(10, 4800, 1.5));
    (left, right)
}

/// The output for the probe: after the module is prepared and loaded, then after `before` has run.
fn probe_output(registry: &Registry, type_id: &str, channels: usize, before: impl FnOnce(&mut dyn Module)) -> Vec<f32> {
    let mut m = fresh(registry, type_id, channels);
    m.load_state(&working_params(type_id)).unwrap();
    before(m.as_mut());
    let (mut left, mut right) = probe();
    run(m.as_mut(), &mut left, (channels == 2).then_some(right.as_mut_slice()));
    if channels == 2 {
        left.extend(right);
    }
    left
}

#[test]
fn reset_and_prepare_leave_every_type_as_after_endless_silence() {
    // Module::reset rule: audio memory cleared, smoothing on target, dynamics as after endless silence on a present key
    // (a gate closed, a compressor and limiter at no reduction). Three seconds is over ten release time constants here.
    let registry = registry();
    for type_id in type_ids(&registry) {
        for channels in [1usize, 2] {
            let silence = probe_output(&registry, &type_id, channels, |m| {
                let mut left = vec![0.0f32; 3 * SR as usize];
                let mut right = left.clone();
                run(m, &mut left, (channels == 2).then_some(right.as_mut_slice()));
            });
            let after_reset = probe_output(&registry, &type_id, channels, |m| {
                let mut left = noise(11, 24_000, 2.0);
                let mut right = noise(12, 24_000, 2.0);
                run(m, &mut left, (channels == 2).then_some(right.as_mut_slice()));
                m.reset();
            });
            let after_prepare = probe_output(&registry, &type_id, channels, |_| {});
            let prepared_again = probe_output(&registry, &type_id, channels, |m| {
                let mut left = noise(13, 24_000, 2.0);
                let mut right = noise(14, 24_000, 2.0);
                run(m, &mut left, (channels == 2).then_some(right.as_mut_slice()));
                m.prepare(&ProcessConfig { sample_rate: SR, max_block: 1024, channels, stereo: StereoMode::Linked }).unwrap();
            });
            for (what, got) in [("reset", &after_reset), ("prepare", &after_prepare), ("a second prepare", &prepared_again)] {
                let worst = got.iter().zip(&silence).map(|(a, b)| (a - b).abs() / b.abs().max(1e-3)).fold(0.0f32, f32::max);
                assert!(worst <= 1e-4, "{type_id}, {channels} channel(s): after {what} the output differs from after silence by {worst} (relative)");
            }
        }
    }
}

#[test]
fn every_type_lists_linked_first_in_its_stereo_modes() {
    let registry = registry();
    for type_id in type_ids(&registry) {
        let modes = registry.create(&type_id).unwrap().stereo_modes();
        assert_eq!(modes.first(), Some(&StereoMode::Linked), "{type_id}: {modes:?}");
        for (i, mode) in modes.iter().enumerate() {
            assert!(!modes[..i].contains(mode), "{type_id}: {mode:?} listed twice");
        }
    }
}

#[test]
fn prepare_refuses_a_mono_instance_that_is_not_linked() {
    let registry = registry();
    for type_id in type_ids(&registry) {
        for stereo in [StereoMode::DualMono, StereoMode::MidSide] {
            let mut m = registry.create(&type_id).unwrap();
            let err = m.prepare(&ProcessConfig { sample_rate: SR, max_block: 1024, channels: 1, stereo }).expect_err(&type_id);
            assert_eq!(
                err,
                DspError::ModulePrepareFailed { module: type_id.clone(), reason: "a mono instance must be stereo linked".into() },
                "{type_id} {stereo:?}"
            );
        }
    }
}

/// Every f32 of a meter is finite and +0.0 or positive (never -0.0), and a component past components reads 0.
fn assert_meter_is_clean(meter: &ModuleMeter, what: &str) {
    let clean = |v: f32| v.to_bits() == 0 || (v.is_finite() && v > 0.0);
    let values = [meter.gr_max_db[0], meter.gr_max_db[1], meter.gr_now_db[0], meter.gr_now_db[1], meter.level];
    assert!(values.iter().all(|v| clean(*v)), "{what}: {meter:?}");
    assert!(meter.components <= 2, "{what}: {meter:?}");
    for c in usize::from(meter.components)..2 {
        assert!(meter.gr_max_db[c].to_bits() == 0 && meter.gr_now_db[c].to_bits() == 0 && meter.state[c] == 0, "{what}: {meter:?}");
    }
}

#[test]
fn every_type_prepares_processes_and_recovers_in_each_of_its_stereo_modes() {
    let registry = registry();
    let poison = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, -f32::MAX, 1e30, -f32::NAN, 0.0];
    for type_id in type_ids(&registry) {
        for &stereo in registry.create(&type_id).unwrap().stereo_modes() {
            let what = format!("{type_id} {stereo:?}");
            let mut m = registry.create(&type_id).unwrap();
            m.prepare(&ProcessConfig { sample_rate: SR, max_block: 1024, channels: 2, stereo }).unwrap();
            m.load_state(&working_params(&type_id)).unwrap();
            let (mut left, mut right) = probe();
            let key = noise(15, 1024, 0.5);
            let params: Vec<_> = m.params().to_vec();
            let mut meters = Vec::with_capacity(64);
            let ops = heap_ops_during(|| {
                for (round, (l, r)) in left.chunks_mut(256).zip(right.chunks_mut(256)).enumerate() {
                    let key_input = match round % 3 {
                        0 => KeyInput::Own,
                        1 => KeyInput::External(&key[..l.len()]),
                        _ => KeyInput::Lost,
                    };
                    m.process(&mut BlockIo { left: l, right: Some(r), key: key_input });
                    meters.push(m.meter());
                    let (index, info) = (round % params.len(), params[round % params.len()]);
                    m.set_param(index, if round % 2 == 0 { info.max } else { info.min });
                }
            });
            assert_eq!(ops, 0, "{what}: heap operations inside audio calls");
            assert!(left.iter().chain(&right).all(|s| s.is_finite()), "{what}: output is not finite");
            for meter in &meters {
                assert_meter_is_clean(meter, &what);
            }
            let mut left: Vec<f32> = (0..2048).map(|i| poison[i % poison.len()]).collect();
            let mut right: Vec<f32> = (0..2048).map(|i| poison[(i + 3) % poison.len()]).collect();
            run(m.as_mut(), &mut left, Some(&mut right));
            assert_meter_is_clean(&m.meter(), &what);
            m.reset();
            let mut left = noise(16, 9600, 0.5);
            let mut right = noise(17, 9600, 0.5);
            run(m.as_mut(), &mut left, Some(&mut right));
            assert!(left.iter().chain(&right).all(|s| s.is_finite()), "{what}: no recovery after bad input");
            assert_meter_is_clean(&m.meter(), &what);
        }
    }
}

#[test]
fn every_param_of_every_type_has_a_valid_description() {
    let registry = registry();
    for type_id in type_ids(&registry) {
        let m = registry.create(&type_id).unwrap();
        let what = |index: usize| format!("{type_id}.{}", m.params()[index].name);
        assert!(!m.label().is_empty() && m.label().len() <= 16 && m.label().is_ascii() && m.label() != "Module", "{type_id}: label {:?}", m.label());
        assert!(["utility", "filter", "eq", "dynamics", "limiter", "reverb", "delay"].contains(&m.category()), "{type_id}: category {:?}", m.category());
        for (index, info) in m.params().iter().enumerate() {
            let meta = m.param_meta(index);
            assert!(!meta.label.is_empty() && meta.label.len() <= 16 && meta.label.is_ascii(), "{}: label {:?}", what(index), meta.label);
            assert!(meta.decimals <= 2, "{}: decimals {}", what(index), meta.decimals);
            assert!(meta.group.is_ascii(), "{}: group {:?}", what(index), meta.group);
            assert!(meta.scale != Scale::Log || info.min > 0.0, "{}: log scale with min {}", what(index), info.min);
            let steps = m.param_steps(index);
            if steps.is_empty() {
                assert!(meta.labels.iter().all(|(value, _)| (info.min..=info.max).contains(value)), "{}: label outside min..max", what(index));
            } else {
                let values: Vec<f32> = meta.labels.iter().map(|(value, _)| *value).collect();
                assert_eq!(values, steps, "{}: one label per step, in order", what(index));
            }
            assert!(meta.labels.iter().all(|(_, text)| !text.is_empty() && text.is_ascii()), "{}: label text", what(index));
            if let Some(depends) = meta.depends {
                let other = m.params().iter().position(|p| p.name == depends.param).unwrap_or_else(|| panic!("{}: depends on unknown {}", what(index), depends.param));
                let other_steps = m.param_steps(other);
                assert!(!other_steps.is_empty(), "{}: depends on {} which is not discrete", what(index), depends.param);
                assert!(depends.values.iter().all(|v| other_steps.contains(v)), "{}: depends values outside the steps of {}", what(index), depends.param);
            }
        }
    }
}
