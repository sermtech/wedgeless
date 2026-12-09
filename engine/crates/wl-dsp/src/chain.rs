//! The seam between the engine (swap, fades, undo) and the graph (what runs inside one chain).
use crate::carry::CarryPlan;
use crate::error::DspError;
use crate::model::ChainSpec;
use crate::model::StereoMode;
use crate::module::{ModuleMeter, ParamInfo};
use std::collections::BTreeMap;

/// Dry key signals of this block: each channel's sanitized mono sum BEFORE its chain. A key therefore leads
/// a module's audio by the latency upstream of that module; this is intended and acts as a small look-ahead.
/// `None` means that channel's signal is currently lost.
#[derive(Clone, Copy)]
pub struct KeyBus<'a> {
    pub channels: &'a [Option<&'a [f32]>],
}

pub struct ChainIo<'a> {
    pub left: &'a mut [f32],
    pub right: Option<&'a mut [f32]>,
    pub keys: KeyBus<'a>,
}

/// What a chain needs to resolve at compile time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompileContext {
    pub sample_rate: u32,
    pub max_block: usize,
    /// 1 or 2, the layout of the channel this chain will run on.
    pub channels: usize,
    /// How many engine channels exist; a key to a channel outside this is an error.
    pub engine_channels: usize,
    /// The channel this chain belongs to.
    pub own_channel: usize,
    pub groups: BTreeMap<String, Vec<usize>>,
    /// The chain runs on an fx target (an fx engine): only here may a wet-only module run (dsp/CONTRACT.md, FX targets).
    pub fx: bool,
}

/// A prepared chain. Built on the control thread, then moved to the audio thread.
/// Module indexes count Module items in signal order, lanes included, Off modules included.
pub trait CompiledChain: Send {
    /// Total latency in samples. Fixed for the life of this object.
    fn latency_samples(&self) -> u32;
    /// Control thread. The chain's settle with no carried state: path_settle(&[]) (dsp/CONTRACT.md, Settle, Composition).
    fn settle_samples(&self) -> u32 {
        0
    }
    /// Control thread. Settle along the longest path (dsp/CONTRACT.md, Settle, Composition) where exact[i] true makes
    /// module i count 0; exact shorter than module_count counts the rest as false. An entry at module_count + s marks
    /// split s (Split items in order) as an exact split, so its lanes' alignment pads count 0.
    fn path_settle(&self, _exact: &[bool]) -> u32 {
        self.settle_samples()
    }
    /// Audio-safe.
    fn process(&mut self, io: &mut ChainIo<'_>);
    /// Audio-safe. Clears all audio memory.
    fn reset(&mut self);
    /// Audio-safe. Fades between wet and the delay-matched dry. Ignored for an Off module.
    fn set_bypass(&mut self, module: usize, bypass: bool);
    /// Audio-safe. Applied to the module's instance.
    fn set_param(&mut self, module: usize, param: usize, value: f32);
    /// Audio-safe. `split` counts Split items in order. Smoothed.
    fn set_lane_mix(&mut self, split: usize, lane: usize, mix_db: f32);
    /// Control thread.
    fn module_index(&self, id: &str) -> Option<usize>;
    /// Control thread. The module's parameters in index order; empty for an Off module.
    fn param_infos(&self, module: usize) -> &'static [ParamInfo];
    /// Control thread. The allowed values of a discrete parameter, ascending; empty for a continuous one, an Off
    /// module or an index out of range.
    fn param_steps(&self, _module: usize, _param: usize) -> &'static [f32] {
        &[]
    }
    /// Control thread. The module's current value of a parameter (Module::param); 0.0 for an Off module or an index
    /// out of range.
    fn param(&self, _module: usize, _param: usize) -> f32 {
        0.0
    }
    /// Control thread. True when the module is set to bypass; false for an Off module or an index out of range.
    fn bypassed(&self, _module: usize) -> bool {
        false
    }
    /// Audio-safe. How many modules this chain indexes, Off included.
    fn module_count(&self) -> usize {
        0
    }
    /// Audio-safe. The meter the module returned after its last process call in this chain; NONE for an Off module,
    /// an index out of range, or a module not processed yet.
    fn meter(&self, _module: usize) -> ModuleMeter {
        ModuleMeter::NONE
    }
    /// Control thread. How many lanes each split has, in split order.
    fn split_lane_counts(&self) -> Vec<usize> {
        Vec::new()
    }
    /// Audio-safe. Non-finite samples cleaned inside the chain since the last call; resets the count.
    fn take_non_finite(&mut self) -> u64 {
        0
    }
    /// The concrete chain, for adopt_from's downcast. The graph returns Some(self).
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }
    /// Audio-safe, no allocation. Copies the audio state of every carried pair of plan from old into self
    /// (dsp/CONTRACT.md, State transfer). False only when an exact pair's copy failed.
    fn adopt_from(&mut self, _old: &dyn CompiledChain, _plan: &CarryPlan) -> bool {
        false
    }
}

pub trait ChainCompiler: Send {
    /// Control thread. Validates, creates and prepares everything, so the result is ready to process.
    fn compile(&self, spec: &ChainSpec, context: &CompileContext) -> Result<Box<dyn CompiledChain>, DspError>;
    /// Control thread. The parameters a module type has, so an Off module's params can be checked by name.
    fn type_params(&self, type_id: &str) -> Result<&'static [ParamInfo], DspError>;
    /// Control thread. The allowed values of a discrete parameter, ascending; empty for a continuous one.
    fn type_param_steps(&self, _type_id: &str, _index: usize) -> Result<&'static [f32], DspError> {
        Ok(&[])
    }
    /// Control thread. The stereo modes a type supports (Module::stereo_modes of a fresh instance).
    fn type_stereo_modes(&self, _type_id: &str) -> Result<&'static [StereoMode], DspError> {
        Ok(&[StereoMode::Linked])
    }
    /// Control thread. Whether a type is wet-only (Module::wet_only of a fresh instance).
    fn type_wet_only(&self, _type_id: &str) -> Result<bool, DspError> {
        Ok(false)
    }
    /// Control thread. A param's work floor (Module::param_work_floor of a fresh instance).
    fn type_param_work_floor(&self, _type_id: &str, _index: usize) -> Result<Option<f32>, DspError> {
        Ok(None)
    }
}
