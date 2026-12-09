//! The trim module: gain in dB and a polarity switch per channel, smoothed, no latency (dsp/CONTRACT.md, Built-in
//! modules, trim).
use crate::error::DspError;
use crate::model::ParamMap;
use crate::module::{BlockIo, Curve, Module, ParamInfo, ParamMeta, ProcessConfig, Scale, Unit, nearest_step, parse_state};
use crate::modules::gain::apply_gains;
use crate::smooth::{Segments, SmoothKind, Smoother, db_to_gain};

const GAIN_RAMP_MS: f32 = 20.0;
const POLARITY_RAMP_MS: f32 = 10.0;
const MIN_DB: f32 = -24.0;
const MAX_DB: f32 = 24.0;
const NAME: &str = "trim";
const PARAMS: [ParamInfo; 2] = [
    ParamInfo { name: "gain_db", min: MIN_DB, max: MAX_DB, default: 0.0 },
    ParamInfo { name: "invert", min: 0.0, max: 3.0, default: 0.0 },
];
/// 0 none, 1 both, 2 left only, 3 right only.
const INVERT_STEPS: [f32; 4] = [0.0, 1.0, 2.0, 3.0];
const INVERT_LABELS: [(f32, &str); 4] = [(0.0, "Normal"), (1.0, "Invert"), (2.0, "Invert L"), (3.0, "Invert R")];

pub struct Trim {
    db: Smoother,
    invert: f32,
    /// The signed polarity of each channel: +1.0 normal, -1.0 inverted, ramping through zero when it changes. A
    /// 1-channel instance uses the left one.
    polarity: [Smoother; 2],
    gain: Segments,
}

impl Trim {
    pub fn new() -> Self {
        let db = PARAMS[0].default;
        Self {
            db: Smoother::new(SmoothKind::Linear, db),
            invert: 0.0,
            polarity: [Smoother::new(SmoothKind::Linear, 1.0), Smoother::new(SmoothKind::Linear, 1.0)],
            gain: Segments::new(db, db_to_gain),
        }
    }

    /// The stored invert step: clamped, on its nearest step (tie up).
    fn store_invert(&mut self, value: f32) -> [f32; 2] {
        self.invert = nearest_step(&INVERT_STEPS, value.clamp(PARAMS[1].min, PARAMS[1].max));
        polarity_of(self.invert)
    }
}

impl Default for Trim {
    fn default() -> Self {
        Self::new()
    }
}

/// The polarity targets (left, right) of an invert step.
fn polarity_of(invert: f32) -> [f32; 2] {
    if invert == 1.0 {
        [-1.0, -1.0]
    } else if invert == 2.0 {
        [-1.0, 1.0]
    } else if invert == 3.0 {
        [1.0, -1.0]
    } else {
        [1.0, 1.0]
    }
}

impl Module for Trim {
    fn prepare(&mut self, config: &ProcessConfig) -> Result<(), DspError> {
        config.check(NAME)?;
        self.db.prepare(config.sample_rate, GAIN_RAMP_MS);
        for polarity in &mut self.polarity {
            polarity.prepare(config.sample_rate, POLARITY_RAMP_MS);
        }
        self.reset();
        Ok(())
    }

    fn latency_samples(&self) -> u32 {
        0
    }

    fn reset(&mut self) {
        self.db.snap(self.db.target());
        for polarity in &mut self.polarity {
            polarity.snap(polarity.target());
        }
        self.gain.snap(&self.db, db_to_gain);
    }

    fn params(&self) -> &'static [ParamInfo] {
        &PARAMS
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if !value.is_finite() {
            return;
        }
        match index {
            0 => self.db.set_target(value.clamp(MIN_DB, MAX_DB)),
            1 => {
                let targets = self.store_invert(value);
                for (polarity, target) in self.polarity.iter_mut().zip(targets) {
                    polarity.set_target(target);
                }
            }
            _ => {}
        }
    }

    fn param(&self, index: usize) -> f32 {
        match index {
            0 => self.db.target(),
            1 => self.invert,
            _ => 0.0,
        }
    }

    fn param_steps(&self, index: usize) -> &'static [f32] {
        if index == 1 { &INVERT_STEPS } else { &[] }
    }

    fn param_meta(&self, index: usize) -> ParamMeta {
        if index == 0 {
            ParamMeta::new("Gain", Unit::Db, Scale::Linear, 1)
        } else {
            ParamMeta { labels: &INVERT_LABELS, ..ParamMeta::new("Polarity", Unit::None, Scale::Linear, 0) }
        }
    }

    fn label(&self) -> &'static str {
        "Trim"
    }

    fn category(&self) -> &'static str {
        "utility"
    }

    fn curves(&self, _sample_rate: u32, _channels: usize, _points: usize) -> Vec<Curve> {
        Vec::new()
    }

    fn process(&mut self, io: &mut BlockIo<'_>) {
        let [left_polarity, right_polarity] = &mut self.polarity;
        apply_gains(io, || {
            if left_polarity.is_settled() && right_polarity.is_settled() && self.gain.is_idle(&self.db) {
                let gain = self.gain.gain();
                ([gain * left_polarity.current(), gain * right_polarity.current()], true)
            } else {
                let gain = self.gain.next(&mut self.db, db_to_gain);
                ([gain * left_polarity.next(), gain * right_polarity.next()], false)
            }
        });
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    /// No audio state outside the smoothers: true for the same type.
    fn adopt_state(&mut self, from: &dyn Module) -> bool {
        from.as_any().is_some_and(|any| any.is::<Self>())
    }

    fn load_state(&mut self, state: &ParamMap) -> Result<(), DspError> {
        let values = parse_state(NAME, &PARAMS, state)?;
        if let Some(db) = values[0] {
            self.db.snap(db.clamp(MIN_DB, MAX_DB));
        }
        if let Some(invert) = values[1] {
            let targets = self.store_invert(invert);
            for (polarity, target) in self.polarity.iter_mut().zip(targets) {
                polarity.snap(target);
            }
        }
        self.gain.snap(&self.db, db_to_gain);
        Ok(())
    }
}
