//! What every processor implements. Rules for each method are binding (dsp/CONTRACT.md).
use crate::error::DspError;
use crate::model::{ParamMap, ParamValue, StereoMode};
use std::collections::BTreeMap;

pub const MAX_BLOCK_FRAMES: usize = 1024;
/// A module reporting more than this is refused at compile.
pub const MAX_MODULE_LATENCY: u32 = 96_000;
/// A chain totalling more than this is refused at compile.
pub const MAX_CHAIN_LATENCY: u32 = 192_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessConfig {
    pub sample_rate: u32,
    /// The largest block `process` will receive, at most MAX_BLOCK_FRAMES.
    pub max_block: usize,
    /// 1 or 2: the chain's layout. Every module is ONE instance.
    pub channels: usize,
    /// How this instance treats two channels; always Linked when channels is 1.
    pub stereo: StereoMode,
}

impl ProcessConfig {
    /// Control thread. The check every module's `prepare` starts with.
    pub fn check(&self, module: &str) -> Result<(), DspError> {
        let reason = if self.sample_rate == 0 {
            "sample rate is 0"
        } else if self.max_block == 0 || self.max_block > MAX_BLOCK_FRAMES {
            "max_block is out of range"
        } else if self.channels != 1 && self.channels != 2 {
            "channels must be 1 or 2"
        } else if self.channels == 1 && self.stereo != StereoMode::Linked {
            "a mono instance must be stereo linked"
        } else {
            return Ok(());
        };
        Err(DspError::ModulePrepareFailed { module: module.to_string(), reason: reason.to_string() })
    }
}

pub const ALL_STEREO_MODES: [StereoMode; 3] = [StereoMode::Linked, StereoMode::DualMono, StereoMode::MidSide];

/// What a module did since the last meter call (dsp/CONTRACT.md, Module API). Every f32 is finite and +0.0 or positive.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModuleMeter {
    /// 0 none (not a dynamics module, or not processed yet); 1 linked or mono; 2 dual mono or mid/side.
    pub components: u8,
    /// The largest gain reduction applied by component c, dB (component 0 = L or M, 1 = R or S).
    pub gr_max_db: [f32; 2],
    /// The reduction at the last sample, dB.
    pub gr_now_db: [f32; 2],
    /// The largest detector level over every detected component, linear.
    pub level: f32,
    /// Per component: 0 closed / idle / not reducing, 1 holding, 2 open / active / reducing.
    pub state: [u8; 2],
    /// Gate: closed-to-open transitions; limiter: sample-guard clamps; others 0.
    pub events: u32,
}

impl ModuleMeter {
    pub const NONE: Self = Self { components: 0, gr_max_db: [0.0; 2], gr_now_db: [0.0; 2], level: 0.0, state: [0; 2], events: 0 };
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParamInfo {
    pub name: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
}

/// The unit a parameter value is shown in (JSON: the DSP-IPC strings).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum Unit {
    #[serde(rename = "")]
    None,
    #[serde(rename = "dB")]
    Db,
    #[serde(rename = "Hz")]
    Hz,
    #[serde(rename = "ms")]
    Ms,
    #[serde(rename = "%")]
    Pct,
    #[serde(rename = ":1")]
    Ratio,
    Q,
    #[serde(rename = "dB/oct")]
    DbPerOct,
    #[serde(rename = "BPM")]
    Bpm,
}

/// How a slider or knob maps travel to value (JSON: "linear", "log").
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scale {
    Linear,
    Log,
}

/// A control is shown only while the discrete param `param` holds one of `values`.
#[derive(Clone, Copy, Debug)]
pub struct Depends {
    pub param: &'static str,
    pub values: &'static [f32],
}

/// What a UI needs to show one parameter (dsp/CONTRACT.md, Parameter descriptions and curves for the UI).
#[derive(Clone, Copy, Debug)]
pub struct ParamMeta {
    /// Short UI name, ASCII, at most 16 chars.
    pub label: &'static str,
    pub unit: Unit,
    /// Log only when min > 0.
    pub scale: Scale,
    /// Display precision, 0..=2.
    pub decimals: u8,
    /// "" or a group name: "Band 1", "Sidechain", "Stereo".
    pub group: &'static str,
    /// A discrete param: one per param_steps entry, same order; a continuous param: special points only.
    pub labels: &'static [(f32, &'static str)],
    pub depends: Option<Depends>,
}

impl ParamMeta {
    /// No group, no labels, no depends.
    pub const fn new(label: &'static str, unit: Unit, scale: Scale, decimals: u8) -> Self {
        Self { label, unit, scale, decimals, group: "", labels: &[], depends: None }
    }
}

/// One curve of a module for the UI (serde: the DSP-IPC Curve shapes; the host adds freq_hz or in_db from curve_axes).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Curve {
    /// Magnitude response in dB at curve_axes' freq_hz.
    Response { label: String, db: Vec<f64> },
    /// Static output level in dB at curve_axes' in_db.
    Transfer { label: String, out_db: Vec<f64> },
    /// Named levels in dB.
    Marks { label: String, values: BTreeMap<String, f64> },
}

/// Curve values are floored at this, never -inf or NaN.
pub const DB_FLOOR: f64 = -200.0;

/// A dB value floored at DB_FLOOR (NaN counts as the floor).
pub fn floor_db(db: f64) -> f64 {
    if db > DB_FLOOR { db } else { DB_FLOOR }
}

/// Control thread. (freq_hz, in_db): `points` log-spaced frequencies from 20 Hz to min(20000, 0.45 fs) inclusive and
/// `points` input levels linear in dB from -80 to 0 dBFS inclusive.
pub fn curve_axes(sample_rate: u32, points: usize) -> (Vec<f64>, Vec<f64>) {
    let top = 20_000f64.min(0.45 * f64::from(sample_rate));
    let last = points.saturating_sub(1).max(1) as f64;
    let freq = (0..points)
        .map(|i| if i + 1 == points && points > 1 { top } else { 20.0 * (top / 20.0).powf(i as f64 / last) })
        .collect();
    let in_db = (0..points).map(|i| -80.0 + 80.0 * i as f64 / last).collect();
    (freq, in_db)
}

/// Control thread. A Response curve from a magnitude in dB at each frequency, floored.
pub fn response_curve(label: &str, freq_hz: &[f64], mut db_at: impl FnMut(f64) -> f64) -> Curve {
    Curve::Response { label: label.to_string(), db: freq_hz.iter().map(|&f| floor_db(db_at(f))).collect() }
}

/// Control thread. A Transfer curve from the output level in dB at each input level, floored.
pub fn transfer_curve(label: &str, in_db: &[f64], mut out_at: impl FnMut(f64) -> f64) -> Curve {
    Curve::Transfer { label: label.to_string(), out_db: in_db.iter().map(|&x| floor_db(out_at(x))).collect() }
}

/// The sidechain for this block.
#[derive(Clone, Copy, Debug)]
pub enum KeyInput<'a> {
    /// Detect from the module's own audio.
    Own,
    /// A mono key, the same length as the audio.
    External(&'a [f32]),
    /// The configured key is gone. The module must ease to NO gain reduction at its release rate:
    /// a compressor releases, a ducker comes back up, a gate opens. Never a step.
    Lost,
}

/// One block, processed in place. `right` is None for a mono instance.
pub struct BlockIo<'a> {
    pub left: &'a mut [f32],
    pub right: Option<&'a mut [f32]>,
    pub key: KeyInput<'a>,
}

pub trait Module: Send {
    /// Control thread. Allocate everything here. Called once before any `process`.
    fn prepare(&mut self, config: &ProcessConfig) -> Result<(), DspError>;
    /// Fixed after `prepare`.
    fn latency_samples(&self) -> u32;
    /// Control thread. Samples needed, from the reset state, before the output matches steady running on a steady signal.
    fn settle_samples(&self) -> u32 {
        0
    }
    /// Audio-safe. Clears audio memory (filters, delays, envelopes); keeps parameters and settles
    /// every smoother on its target.
    fn reset(&mut self);
    /// Stable order; `set_param` and `param` use these indexes.
    fn params(&self) -> &'static [ParamInfo];
    /// Audio-safe. The value is clamped to the parameter's range and smoothed by the module.
    fn set_param(&mut self, index: usize, value: f32);
    /// The target value set last.
    fn param(&self, index: usize) -> f32;
    /// Audio-safe: no allocation, locks, I/O, or panics on any finite or non-finite input.
    fn process(&mut self, io: &mut BlockIo<'_>);
    /// Control thread. Every value needed to reproduce this module's settings: each parameter by name.
    fn save_state(&self) -> ParamMap {
        let mut state = ParamMap::new();
        for (index, info) in self.params().iter().enumerate() {
            state.insert(info.name.to_string(), ParamValue::Number(f64::from(self.param(index))));
        }
        state
    }
    /// Control thread. Values are clamped to range and applied at once with no ramp (smoothers snap).
    /// An unknown name or a non-finite or wrongly typed value is an error and changes nothing.
    fn load_state(&mut self, state: &ParamMap) -> Result<(), DspError>;
    /// The version of this type's saved state. A spec with another version is refused at compile.
    fn type_version(&self) -> u32 {
        1
    }
    /// Allowed non-null flavors.
    fn flavors(&self) -> &'static [&'static str] {
        &[]
    }
    /// Allowed values of a discrete param, ascending. Empty for a continuous param.
    fn param_steps(&self, _index: usize) -> &'static [f32] {
        &[]
    }
    /// The stereo modes this type supports on a 2-channel instance, Linked first. Linked must be in the list.
    fn stereo_modes(&self) -> &'static [StereoMode] {
        &[StereoMode::Linked]
    }
    /// Audio-safe. What the module did since the last meter call; gr_now_db and state are the values at the last
    /// processed sample. A call starts a new span: gr_max_db[c] restarts at gr_now_db[c], level at 0, events at 0.
    fn meter(&mut self) -> ModuleMeter {
        ModuleMeter::NONE
    }
    /// The concrete module, for adopt_state's downcast. A module that adopts returns Some(self).
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }
    /// Audio-safe, no allocation, bounded by the module's own state size. Copies the AUDIO state of `from` (the same
    /// type, prepared with the same ProcessConfig) into self; parameter targets, smoothers, coefficients and the stereo
    /// mode stay self's. All or nothing: false, self exactly as before, when from is another type, a buffer size
    /// differs, either instance runs an in-module transition, or a filter of from is still moving (dsp/CONTRACT.md,
    /// Module API). True when everything was copied.
    fn adopt_state(&mut self, _from: &dyn Module) -> bool {
        false
    }
    /// Control thread, pure: how a UI shows param `index`, from the type alone, never from current values. Default: the
    /// param's name, no unit, linear, 2 decimals, no group, labels or depends.
    fn param_meta(&self, index: usize) -> ParamMeta {
        ParamMeta::new(self.params()[index].name, Unit::None, Scale::Linear, 2)
    }
    /// Control thread, pure: the type's UI name. A module with no type id of its own gets "Module".
    fn label(&self) -> &'static str {
        "Module"
    }
    /// Control thread, pure: one of "utility", "filter", "eq", "dynamics", "limiter", "reverb", "delay".
    fn category(&self) -> &'static str {
        "utility"
    }
    /// Control thread, may allocate, never touches the audio thread, no prepare needed: the curves of the module's TARGET
    /// params (the values set last) for the host's curve_axes(sample_rate, points); at most `points` values each.
    /// `channels` matters only to the eq placements. Default: none.
    fn curves(&self, _sample_rate: u32, _channels: usize, _points: usize) -> Vec<Curve> {
        Vec::new()
    }
    /// Pure: true when the output never contains the input (reverb, delay). Such a type runs on fx targets only, and the
    /// graph bypasses it by ramping its feed, never by mixing its input in (dsp/CONTRACT.md, FX targets).
    fn wet_only(&self) -> bool {
        false
    }
    /// Control thread, before prepare: the spec's flavor (None is the type's default). The graph has already refused a
    /// flavor outside flavors(). Default: one sound, nothing to set.
    fn set_flavor(&mut self, _flavor: Option<&str>) -> Result<(), DspError> {
        Ok(())
    }
    /// Pure: Some(f) when continuous param `index` gates extra per-sample work while its value is above f (reverb
    /// early_db, delay duck_db); such a raise goes through the discrete-switch admission rule (dsp/CONTRACT.md, FX
    /// targets, Engine rule 8). Default: None.
    fn param_work_floor(&self, _index: usize) -> Option<f32> {
        None
    }
}

/// Control thread. The values of a saved state by parameter index; an unknown name or a non-finite, out-of-f32-range
/// or wrongly typed value is an error, so the caller applies nothing.
pub fn parse_state(module: &str, params: &[ParamInfo], state: &ParamMap) -> Result<Vec<Option<f32>>, DspError> {
    let mut values = vec![None; params.len()];
    for (name, entry) in state {
        let Some(index) = params.iter().position(|info| info.name == name) else {
            return Err(DspError::UnknownParam { module: module.to_string(), param: name.clone() });
        };
        match entry {
            ParamValue::Number(n) if n.is_finite() && (*n as f32).is_finite() => values[index] = Some(*n as f32),
            other => {
                return Err(DspError::BadValue { what: format!("{module}.{name}"), value: format!("{other:?}") });
            }
        }
    }
    Ok(values)
}

/// Audio-safe. The nearest of the ascending steps; a tie goes to the higher step. No steps, or a non-finite value,
/// returns the value unchanged.
pub fn nearest_step(steps: &[f32], value: f32) -> f32 {
    if !value.is_finite() {
        return value;
    }
    let mut best = value;
    let mut best_distance = f32::INFINITY;
    for &step in steps {
        let distance = (step - value).abs();
        if distance <= best_distance {
            best = step;
            best_distance = distance;
        }
    }
    best
}

pub type ModuleFactory = fn() -> Box<dyn Module>;

#[derive(Clone, Default)]
pub struct Registry {
    factories: BTreeMap<String, ModuleFactory>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registering a type twice is a programming error.
    pub fn register(&mut self, type_id: &str, factory: ModuleFactory) {
        let previous = self.factories.insert(type_id.to_string(), factory);
        assert!(previous.is_none(), "module type {type_id:?} registered twice");
    }

    pub fn create(&self, type_id: &str) -> Result<Box<dyn Module>, DspError> {
        self.factories.get(type_id).map(|factory| factory()).ok_or_else(|| DspError::UnknownModuleType(type_id.to_string()))
    }

    pub fn type_ids(&self) -> impl Iterator<Item = &str> {
        self.factories.keys().map(String::as_str)
    }
}
