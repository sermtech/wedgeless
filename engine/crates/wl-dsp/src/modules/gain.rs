//! The gain module: one parameter in dB, smoothed, no latency (dsp/CONTRACT.md, Gain module).
use crate::error::DspError;
use crate::model::ParamMap;
use crate::module::{BlockIo, Curve, Module, ParamInfo, ParamMeta, ProcessConfig, Scale, Unit, parse_state};
use crate::smooth::{Segments, SmoothKind, Smoother, gain_or_silence as db_to_gain};

const RAMP_MS: f32 = 20.0;
const MIN_DB: f32 = -90.0;
const MAX_DB: f32 = 24.0;
const NAME: &str = "gain";
const PARAMS: [ParamInfo; 1] = [ParamInfo { name: "gain_db", min: MIN_DB, max: MAX_DB, default: 0.0 }];

pub struct Gain {
    db: Smoother,
    gain: Segments,
}

impl Gain {
    pub fn new() -> Self {
        let db = PARAMS[0].default;
        Self { db: Smoother::new(SmoothKind::Linear, db), gain: Segments::new(db, db_to_gain) }
    }
}

impl Default for Gain {
    fn default() -> Self {
        Self::new()
    }
}

/// Audio-safe. Multiplies each channel by its gain per sample (left, right). `step` gives each sample's gains and
/// whether they have settled; settled gains apply to the rest of the block with no further calls.
pub(crate) fn apply_gains(io: &mut BlockIo<'_>, mut step: impl FnMut() -> ([f32; 2], bool)) {
    let frames = io.left.len();
    let mut right = io.right.as_deref_mut();
    for i in 0..frames {
        let ([left_gain, right_gain], settled) = step();
        if settled {
            for sample in io.left[i..].iter_mut() {
                *sample *= left_gain;
            }
            if let Some(right) = right.as_deref_mut() {
                for sample in right.iter_mut().skip(i) {
                    *sample *= right_gain;
                }
            }
            return;
        }
        io.left[i] *= left_gain;
        if let Some(sample) = right.as_deref_mut().and_then(|r| r.get_mut(i)) {
            *sample *= right_gain;
        }
    }
}

impl Module for Gain {
    fn prepare(&mut self, config: &ProcessConfig) -> Result<(), DspError> {
        config.check(NAME)?;
        self.db.prepare(config.sample_rate, RAMP_MS);
        self.reset();
        Ok(())
    }

    fn latency_samples(&self) -> u32 {
        0
    }

    fn reset(&mut self) {
        self.db.snap(self.db.target());
        self.gain.snap(&self.db, db_to_gain);
    }

    fn params(&self) -> &'static [ParamInfo] {
        &PARAMS
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if index == 0 && value.is_finite() {
            self.db.set_target(value.clamp(MIN_DB, MAX_DB));
        }
    }

    fn param(&self, index: usize) -> f32 {
        if index == 0 { self.db.target() } else { 0.0 }
    }

    fn param_meta(&self, _index: usize) -> ParamMeta {
        ParamMeta::new("Gain", Unit::Db, Scale::Linear, 1)
    }

    fn label(&self) -> &'static str {
        "Gain"
    }

    fn category(&self) -> &'static str {
        "utility"
    }

    fn curves(&self, _sample_rate: u32, _channels: usize, _points: usize) -> Vec<Curve> {
        Vec::new()
    }

    fn process(&mut self, io: &mut BlockIo<'_>) {
        apply_gains(io, || {
            if self.gain.is_idle(&self.db) {
                ([self.gain.gain(); 2], true)
            } else {
                ([self.gain.next(&mut self.db, db_to_gain); 2], false)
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
        if let Some(db) = parse_state(NAME, &PARAMS, state)?[0] {
            self.db.snap(db.clamp(MIN_DB, MAX_DB));
            self.gain.snap(&self.db, db_to_gain);
        }
        Ok(())
    }
}
