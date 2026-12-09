//! wl-dsp instances (CORE-API 7), built on the control thread: input strips (a chain document compiled by
//! the graph), the phone bus (eq tilt and limiter), the listen limiter and the two shared effects.
use crate::consts::{BLOCK, RATE};
use wl_dsp::chain::{ChainCompiler, CompileContext, CompiledChain};
use wl_dsp::error::DspError;
use wl_dsp::graph::GraphCompiler;
use wl_dsp::model::{Activity, ChainItem, ChainSpec, ModuleSource, ModuleSpec, ParamMap, ParamValue, PathKind, Profile, StereoMode};
use wl_dsp::module::{Module, ParamInfo, ProcessConfig, Registry};
use wl_core::types::{ErrorCode, FxKind};

pub(crate) fn registry() -> Registry {
    let mut r = Registry::new();
    wl_dsp::modules::register_builtin(&mut r);
    r
}

fn module(id: &str, type_id: &str, activity: Activity) -> ModuleSpec {
    ModuleSpec {
        id: id.to_string(),
        type_id: type_id.to_string(),
        type_version: 1,
        flavor: None,
        source: ModuleSource::Internal,
        activity,
        stereo: StereoMode::Linked,
        params: ParamMap::new(),
        key: Vec::new(),
    }
}

/// The strip an input gets when the saved state has none: the five instances of CORE-API 7 in order, at their
/// defaults, gate and compressor bypassed (our reading: a new input passes unchanged).
pub(crate) fn default_strip(input: u32) -> ChainSpec {
    let items = [
        module("trim", "trim", Activity::Active),
        module("cut", "cut", Activity::Active),
        module("gate", "gate", Activity::Bypassed),
        module("eq", "eq", Activity::Active),
        module("comp", "compressor", Activity::Bypassed),
    ]
    .into_iter()
    .map(|module| ChainItem::Module { module })
    .collect();
    ChainSpec { schema: 1, name: format!("in-{input}"), profile: Profile::Live, path: PathKind::Insert, items }
}

/// Compiles an input strip for device channel `ch` (0-based), mono or a stereo pair.
pub(crate) fn compile_strip(
    compiler: &GraphCompiler,
    spec: &ChainSpec,
    ch: usize,
    stereo: bool,
) -> Result<Box<dyn CompiledChain>, DspError> {
    let context = CompileContext {
        sample_rate: RATE,
        max_block: BLOCK,
        channels: if stereo { 2 } else { 1 },
        engine_channels: crate::consts::MAX_IN,
        own_channel: ch,
        groups: Default::default(),
        fx: false,
    };
    compiler.compile(spec, &context)
}

/// The module in signal order (the compiled chain's index) with this id.
pub(crate) fn module_index(spec: &ChainSpec, id: &str) -> Option<(usize, ModuleSpec)> {
    spec.modules().into_iter().enumerate().find(|(_, m)| m.id == id).map(|(i, m)| (i, m.clone()))
}

pub(crate) fn module_mut<'a>(spec: &'a mut ChainSpec, id: &str) -> Option<&'a mut ModuleSpec> {
    for item in spec.items.iter_mut() {
        match item {
            ChainItem::Module { module } => {
                if module.id == id {
                    return Some(module);
                }
            }
            ChainItem::Split { lanes, .. } => {
                for lane in lanes.iter_mut() {
                    if let Some(m) = lane.modules.iter_mut().find(|m| m.id == id) {
                        return Some(m);
                    }
                }
            }
        }
    }
    None
}

/// A param value inside its descriptor's range: `out_of_range` otherwise (also for text and non-finite values).
pub(crate) fn param_value(info: &ParamInfo, value: &ParamValue) -> Result<f32, ErrorCode> {
    let v = match value {
        ParamValue::Number(n) if n.is_finite() => *n as f32,
        ParamValue::Flag(b) => *b as u8 as f32,
        _ => return Err(ErrorCode::OutOfRange),
    };
    if !v.is_finite() || v < info.min || v > info.max {
        return Err(ErrorCode::OutOfRange);
    }
    Ok(v)
}

pub(crate) fn param_index(m: &dyn Module, name: &str) -> Option<usize> {
    m.params().iter().position(|p| p.name == name)
}

fn number_map(pairs: &[(&str, f32)]) -> ParamMap {
    pairs.iter().map(|(k, v)| (k.to_string(), ParamValue::Number(*v as f64))).collect()
}

fn prepared(registry: &Registry, type_id: &str, flavor: Option<&str>, params: &ParamMap) -> Result<Box<dyn Module>, DspError> {
    let mut m = registry.create(type_id)?;
    m.set_flavor(flavor)?;
    m.prepare(&ProcessConfig { sample_rate: RATE, max_block: BLOCK, channels: 2, stereo: StereoMode::Linked })?;
    m.load_state(params)?;
    Ok(m)
}

/// Pivot of the phone bus tilt (our reading).
const TILT_PIVOT_HZ: f32 = 1000.0;

/// The phone bus tone EQ: band 1 as a tilt (type 7) of `tilt_db` (CORE-API 5.1: -3 / 0 / +3). Returns the module
/// and the index of the tilt's gain param.
pub(crate) fn phone_eq(registry: &Registry, tilt_db: f32) -> Result<(Box<dyn Module>, usize), DspError> {
    let params = number_map(&[("b1_on", 1.0), ("b1_type", 7.0), ("b1_freq_hz", TILT_PIVOT_HZ), ("b1_gain_db", tilt_db)]);
    let m = prepared(registry, "eq", None, &params)?;
    let index = param_index(m.as_ref(), "b1_gain_db").ok_or_else(|| DspError::UnknownModuleType("eq b1_gain_db".into()))?;
    Ok((m, index))
}

/// A linked stereo limiter at `ceiling_db` (param 0 is its ceiling).
pub(crate) fn limiter(registry: &Registry, ceiling_db: f32) -> Result<Box<dyn Module>, DspError> {
    prepared(registry, "limiter", None, &number_map(&[("ceiling_db", ceiling_db)]))
}

pub(crate) fn fx_type(kind: FxKind) -> &'static str {
    match kind {
        FxKind::Reverb => "reverb",
        FxKind::Delay => "delay",
    }
}

/// One shared effect (wet only), stereo, with its flavor and params (numbers only).
pub(crate) fn fx_module(registry: &Registry, kind: FxKind, flavor: &str, params: &ParamMap) -> Result<Box<dyn Module>, DspError> {
    let numbers: ParamMap = params.iter().filter(|(_, v)| matches!(v, ParamValue::Number(_))).map(|(k, v)| (k.clone(), v.clone())).collect();
    prepared(registry, fx_type(kind), Some(flavor), &numbers)
}
