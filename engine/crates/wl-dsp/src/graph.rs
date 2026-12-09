//! The chain graph: compiles a ChainSpec into a runnable chain (dsp/CONTRACT.md, Graph).
//! Everything the audio side needs is allocated in compile; process, set_bypass, set_param, set_lane_mix, reset,
//! meter and module_count never allocate, lock or panic. Every module is one instance; stereo modes live inside it.
use crate::carry::CarryPlan;
use crate::chain::{ChainCompiler, ChainIo, CompileContext, CompiledChain, KeyBus};
use crate::delay::DelayLine;
use crate::error::DspError;
use crate::model::{
    Activity, ChainItem, ChainSpec, KeyRef, MAX_LANE_MIX_DB, MIN_LANE_MIX_DB, ModuleSource, ModuleSpec, StereoMode,
};
use crate::module::{
    BlockIo, KeyInput, MAX_BLOCK_FRAMES, MAX_CHAIN_LATENCY, MAX_MODULE_LATENCY, Module, ModuleMeter, ParamInfo,
    ProcessConfig, Registry, nearest_step,
};
use crate::rt::sanitize;
use crate::smooth::{Segments, SmoothKind, Smoother, gain_or_silence};
use crate::validate::{bad, stereo_name, validate_chain};
use std::f32::consts::FRAC_PI_2;

pub const BYPASS_FADE_MS: f32 = 10.0;
pub const LANE_MIX_RAMP_MS: f32 = 20.0;

/// Group key sums stay inside this so they are always finite.
const KEY_LIMIT: f32 = 1e6;

pub struct GraphCompiler {
    registry: Registry,
}

impl GraphCompiler {
    pub fn new(registry: Registry) -> Self {
        Self { registry }
    }
}

enum KeyPlan {
    Own,
    Channel(usize),
    Group(Vec<usize>),
}

struct ModuleNode {
    id: String,
    infos: &'static [ParamInfo],
    key: KeyPlan,
    /// None for an Off module.
    instance: Option<Box<dyn Module>>,
    /// What the instance's meter returned after its last process call.
    meter: ModuleMeter,
    latency: u32,
    /// One per chain channel when latency is above 0: the dry signal delayed to match the module.
    dry_delays: Vec<DelayLine>,
    /// Wet share, 1.0 active and 0.0 bypassed.
    wet: Smoother,
    wet_gain: Segments,
    /// After a non-finite reset: samples left on the delay-matched dry, until the module's latency has passed.
    recovery_hold: u32,
    /// After the hold: the share of the module's own output, fading from 0.0 back to 1.0.
    recovery: Smoother,
    recovery_gain: Segments,
    /// Non-finite samples cleaned from this module's output since take_non_finite.
    non_finite: u64,
    /// Module::wet_only: `wet` is then the share of the FEED, and nothing of the input reaches the output.
    wet_only: bool,
}

struct LaneNode {
    modules: Vec<usize>,
    /// One per chain channel when the lane is shorter than the longest lane.
    delays: Vec<DelayLine>,
    mix_db: Smoother,
    mix_gain: Segments,
    left: Vec<f32>,
    right: Vec<f32>,
}

struct SplitNode {
    lanes: Vec<LaneNode>,
    sum_left: Vec<f32>,
    sum_right: Vec<f32>,
    /// Non-finite samples cleaned from this split's sum since take_non_finite.
    non_finite: u64,
}

#[derive(Clone, Copy)]
enum Item {
    Module(usize),
    Split(usize),
}

struct Scratch {
    dry_left: Vec<f32>,
    dry_right: Vec<f32>,
    key: Vec<f32>,
}

struct Graph {
    stereo: bool,
    max_block: usize,
    latency: u32,
    items: Vec<Item>,
    modules: Vec<ModuleNode>,
    splits: Vec<SplitNode>,
    scratch: Scratch,
}

fn source_name(source: &ModuleSource) -> String {
    match source {
        ModuleSource::Internal => "internal".to_string(),
        ModuleSource::Board { board } => format!("board {board:?}"),
        ModuleSource::Plugin { format, vendor, .. } => format!("plugin {format} {vendor:?}"),
    }
}

fn check_chain_latency(latency: u32) -> Result<(), DspError> {
    if latency > MAX_CHAIN_LATENCY { Err(bad("chain latency", latency)) } else { Ok(()) }
}

fn count_bad(audio: &[f32]) -> usize {
    audio.iter().filter(|s| !s.is_finite()).count()
}

fn clamp_mix(db: f32) -> f32 {
    db.clamp(MIN_LANE_MIX_DB, MAX_LANE_MIX_DB)
}

/// Share of the wet path for a fade position: 0 is all dry, 1 is all wet. Both paths are correlated, so the
/// two gains sum to 1.
fn wet_gain(position: f32) -> f32 {
    if position >= 1.0 {
        1.0
    } else if position <= 0.0 {
        0.0
    } else {
        let s = (position * FRAC_PI_2).sin();
        s * s
    }
}

/// In this order: type version, flavor, stereo mode.
fn check_instance(instance: &dyn Module, spec: &ModuleSpec) -> Result<(), DspError> {
    let refuse = |reason: String| Err(DspError::ModulePrepareFailed { module: spec.id.clone(), reason });
    if spec.type_version != instance.type_version() {
        return refuse(format!("type version {} is not {}", spec.type_version, instance.type_version()));
    }
    if let Some(flavor) = &spec.flavor {
        if !instance.flavors().contains(&flavor.as_str()) {
            return refuse(format!("unknown flavor {flavor:?}"));
        }
    }
    if !instance.stereo_modes().contains(&spec.stereo) {
        return refuse(format!("stereo mode {} is not supported by {}", stereo_name(spec.stereo), spec.type_id));
    }
    Ok(())
}

fn build_module(registry: &Registry, spec: &ModuleSpec, context: &CompileContext) -> Result<ModuleNode, DspError> {
    let mut node = ModuleNode {
        id: spec.id.clone(),
        infos: &[],
        key: KeyPlan::Own,
        instance: None,
        meter: ModuleMeter::NONE,
        latency: 0,
        dry_delays: Vec::new(),
        wet: Smoother::new(SmoothKind::Linear, 1.0),
        wet_gain: Segments::new(1.0, wet_gain),
        recovery_hold: 0,
        recovery: Smoother::new(SmoothKind::Linear, 1.0),
        recovery_gain: Segments::new(1.0, wet_gain),
        non_finite: 0,
        wet_only: false,
    };
    if spec.activity == Activity::Off {
        return Ok(node);
    }
    if spec.source != ModuleSource::Internal {
        return Err(DspError::UnsupportedSource { module: spec.id.clone(), source: source_name(&spec.source) });
    }
    // Validation has refused a non-Linked mode on a 1-channel context already.
    let stereo = if context.channels == 1 { StereoMode::Linked } else { spec.stereo };
    let config =
        ProcessConfig { sample_rate: context.sample_rate, max_block: context.max_block, channels: context.channels, stereo };
    let mut instance = registry.create(&spec.type_id)?;
    check_instance(instance.as_ref(), spec)?;
    node.wet_only = instance.wet_only();
    if node.wet_only && (!context.fx || context.channels == 1) {
        return Err(DspError::ModulePrepareFailed {
            module: spec.id.clone(),
            reason: format!("{} runs on fx targets only", spec.type_id),
        });
    }
    instance.set_flavor(spec.flavor.as_deref())?;
    instance.prepare(&config)?;
    instance.load_state(&spec.params)?;
    node.infos = instance.params();
    node.latency = instance.latency_samples();
    node.instance = Some(instance);
    if node.latency > MAX_MODULE_LATENCY {
        return Err(bad(&format!("latency of module {:?}", spec.id), node.latency));
    }
    if node.latency > 0 {
        for _ in 0..context.channels {
            node.dry_delays.push(DelayLine::fixed(node.latency as usize));
        }
    }
    node.key = match spec.key.first().map(|k| &k.source) {
        None | Some(KeyRef::Own) => KeyPlan::Own,
        Some(KeyRef::Channel { channel }) => KeyPlan::Channel(*channel),
        Some(KeyRef::Group { group }) => match context.groups.get(group) {
            Some(members) => KeyPlan::Group(members.clone()),
            None => return Err(DspError::InvalidSpec(vec![format!("module {:?}: key group {group:?} does not exist", spec.id)])),
        },
    };
    let wet_start = if spec.activity == Activity::Bypassed { 0.0 } else { 1.0 };
    node.wet = Smoother::new(SmoothKind::Linear, wet_start);
    node.wet.prepare(context.sample_rate, BYPASS_FADE_MS);
    node.wet_gain = Segments::new(wet_start, wet_gain);
    node.recovery.prepare(context.sample_rate, BYPASS_FADE_MS);
    Ok(node)
}

impl ChainCompiler for GraphCompiler {
    fn type_params(&self, type_id: &str) -> Result<&'static [ParamInfo], DspError> {
        Ok(self.registry.create(type_id)?.params())
    }

    fn type_param_steps(&self, type_id: &str, index: usize) -> Result<&'static [f32], DspError> {
        Ok(self.registry.create(type_id)?.param_steps(index))
    }

    fn type_stereo_modes(&self, type_id: &str) -> Result<&'static [StereoMode], DspError> {
        Ok(self.registry.create(type_id)?.stereo_modes())
    }

    fn type_wet_only(&self, type_id: &str) -> Result<bool, DspError> {
        Ok(self.registry.create(type_id)?.wet_only())
    }

    fn type_param_work_floor(&self, type_id: &str, index: usize) -> Result<Option<f32>, DspError> {
        Ok(self.registry.create(type_id)?.param_work_floor(index))
    }

    fn compile(&self, spec: &ChainSpec, context: &CompileContext) -> Result<Box<dyn CompiledChain>, DspError> {
        if context.sample_rate == 0 {
            return Err(bad("sample_rate", context.sample_rate));
        }
        if context.channels != 1 && context.channels != 2 {
            return Err(bad("channels", context.channels));
        }
        if context.max_block == 0 || context.max_block > MAX_BLOCK_FRAMES {
            return Err(bad("max_block", context.max_block));
        }
        validate_chain(spec, Some(context))?;
        let stereo = context.channels == 2;
        let buffer = |on: bool| if on { vec![0.0f32; context.max_block] } else { Vec::new() };
        let mut graph = Graph {
            stereo,
            max_block: context.max_block,
            latency: 0,
            items: Vec::new(),
            modules: Vec::new(),
            splits: Vec::new(),
            scratch: Scratch { dry_left: buffer(true), dry_right: buffer(stereo), key: buffer(true) },
        };
        for entry in &spec.items {
            match entry {
                ChainItem::Module { module } => {
                    let node = build_module(&self.registry, module, context)?;
                    graph.latency = graph.latency.saturating_add(node.latency);
                    check_chain_latency(graph.latency)?;
                    graph.items.push(Item::Module(graph.modules.len()));
                    graph.modules.push(node);
                }
                ChainItem::Split { lanes, .. } => {
                    let mut built = Vec::new();
                    for lane in lanes {
                        let mut indexes = Vec::new();
                        let mut latency = 0u32;
                        for module in &lane.modules {
                            let node = build_module(&self.registry, module, context)?;
                            latency = latency.saturating_add(node.latency);
                            check_chain_latency(latency)?;
                            indexes.push(graph.modules.len());
                            graph.modules.push(node);
                        }
                        let start_db = clamp_mix(lane.mix_db);
                        let mut mix_db = Smoother::new(SmoothKind::Linear, start_db);
                        mix_db.prepare(context.sample_rate, LANE_MIX_RAMP_MS);
                        built.push((latency, LaneNode {
                            modules: indexes,
                            delays: Vec::new(),
                            mix_db,
                            mix_gain: Segments::new(start_db, gain_or_silence),
                            left: buffer(true),
                            right: buffer(stereo),
                        }));
                    }
                    let longest = built.iter().map(|(latency, _)| *latency).max().unwrap_or(0);
                    for (latency, lane) in &mut built {
                        let pad = (longest - *latency) as usize;
                        if pad > 0 {
                            for _ in 0..context.channels {
                                lane.delays.push(DelayLine::fixed(pad));
                            }
                        }
                    }
                    graph.latency = graph.latency.saturating_add(longest);
                    check_chain_latency(graph.latency)?;
                    graph.items.push(Item::Split(graph.splits.len()));
                    graph.splits.push(SplitNode {
                        lanes: built.into_iter().map(|(_, lane)| lane).collect(),
                        sum_left: buffer(true),
                        sum_right: buffer(stereo),
                        non_finite: 0,
                    });
                }
            }
        }
        Ok(Box::new(graph))
    }
}

/// The key for this block. A group sums its present members into buf.
fn resolve_key<'a, 'k: 'a>(plan: &KeyPlan, keys: &KeyBus<'k>, offset: usize, frames: usize, buf: &'a mut [f32]) -> KeyInput<'a> {
    let bus = |channel: usize| -> Option<&'k [f32]> {
        keys.channels.get(channel).copied().flatten().and_then(|s| s.get(offset..offset + frames))
    };
    match plan {
        KeyPlan::Own => KeyInput::Own,
        KeyPlan::Channel(channel) => match bus(*channel) {
            Some(signal) => KeyInput::External(signal),
            None => KeyInput::Lost,
        },
        KeyPlan::Group(members) => {
            let sum = &mut buf[..frames];
            sum.fill(0.0);
            let mut any = false;
            for member in members {
                if let Some(signal) = bus(*member) {
                    any = true;
                    for (total, value) in sum.iter_mut().zip(signal) {
                        if value.is_finite() {
                            *total = (*total + *value).clamp(-KEY_LIMIT, KEY_LIMIT);
                        }
                    }
                }
            }
            if any { KeyInput::External(sum) } else { KeyInput::Lost }
        }
    }
}

fn run_module(
    node: &mut ModuleNode,
    scratch: &mut Scratch,
    left: &mut [f32],
    mut right: Option<&mut [f32]>,
    keys: &KeyBus<'_>,
    offset: usize,
) {
    if node.wet_only {
        run_wet_only(node, &mut scratch.key, left, right, keys, offset);
        return;
    }
    let Some(instance) = node.instance.as_mut() else { return };
    let frames = left.len();
    let Scratch { dry_left, dry_right, key: key_buf } = scratch;
    dry_left[..frames].copy_from_slice(left);
    if let Some(r) = right.as_deref() {
        dry_right[..frames].copy_from_slice(r);
    }
    if let Some(line) = node.dry_delays.get_mut(0) {
        line.process(&mut dry_left[..frames]);
    }
    if right.is_some() {
        if let Some(line) = node.dry_delays.get_mut(1) {
            line.process(&mut dry_right[..frames]);
        }
    }
    let key = resolve_key(&node.key, keys, offset, frames, key_buf);
    instance.process(&mut BlockIo { left: &mut *left, right: right.as_deref_mut(), key });
    node.meter = instance.meter();
    let bad = count_bad(left) + right.as_deref().map_or(0, count_bad);
    if bad > 0 {
        // A non-finite sample on either channel spoils the whole module for this block: the instance restarts clean
        // and the output is the delay-matched dry input on both channels.
        instance.reset();
        node.non_finite += bad as u64;
        left.copy_from_slice(&dry_left[..frames]);
        if let Some(r) = right.as_deref_mut() {
            r.copy_from_slice(&dry_right[..frames]);
        }
        // The module's memory is empty now: stay on dry until its latency has passed, then fade back.
        node.recovery_hold = node.latency;
        node.recovery.snap(0.0);
        node.recovery_gain.snap(&node.recovery, wet_gain);
    } else if node.recovery_hold > 0 || node.recovery.target() < 1.0 || !node.recovery_gain.is_idle(&node.recovery) {
        for i in 0..frames {
            let own = if node.recovery_hold > 0 {
                node.recovery_hold -= 1;
                0.0
            } else {
                node.recovery.set_target(1.0);
                node.recovery_gain.next(&mut node.recovery, wet_gain)
            };
            let dry = 1.0 - own;
            left[i] = left[i] * own + dry_left[i] * dry;
            if let Some(r) = right.as_deref_mut() {
                r[i] = r[i] * own + dry_right[i] * dry;
            }
        }
    }
    if node.wet_gain.is_idle(&node.wet) {
        if node.wet.target() < 1.0 {
            left.copy_from_slice(&dry_left[..frames]);
            if let Some(r) = right.as_deref_mut() {
                r.copy_from_slice(&dry_right[..frames]);
            }
        }
        return;
    }
    for i in 0..frames {
        let wet = node.wet_gain.next(&mut node.wet, wet_gain);
        let dry = 1.0 - wet;
        left[i] = left[i] * wet + dry_left[i] * dry;
        if let Some(r) = right.as_deref_mut() {
            r[i] = r[i] * wet + dry_right[i] * dry;
        }
    }
}

/// A wet-only module (dsp/CONTRACT.md, FX targets, Engine rule 4). Bypass ramps its FEED to 0 and its own output (the
/// ringing tail) stays; a block with a non-finite sample resets the instance and is silence (there is no dry copy), then
/// the module's own output fades back in over BYPASS_FADE_MS.
fn run_wet_only(
    node: &mut ModuleNode,
    key_buf: &mut [f32],
    left: &mut [f32],
    mut right: Option<&mut [f32]>,
    keys: &KeyBus<'_>,
    offset: usize,
) {
    let Some(instance) = node.instance.as_mut() else { return };
    let frames = left.len();
    if node.wet_gain.is_idle(&node.wet) {
        if node.wet.target() < 1.0 {
            left.fill(0.0);
            if let Some(r) = right.as_deref_mut() {
                r.fill(0.0);
            }
        }
    } else {
        for i in 0..frames {
            let feed = node.wet_gain.next(&mut node.wet, wet_gain);
            left[i] *= feed;
            if let Some(r) = right.as_deref_mut() {
                r[i] *= feed;
            }
        }
    }
    let key = resolve_key(&node.key, keys, offset, frames, key_buf);
    instance.process(&mut BlockIo { left: &mut *left, right: right.as_deref_mut(), key });
    node.meter = instance.meter();
    let bad = count_bad(left) + right.as_deref().map_or(0, count_bad);
    if bad > 0 {
        instance.reset();
        node.non_finite += bad as u64;
        left.fill(0.0);
        if let Some(r) = right.as_deref_mut() {
            r.fill(0.0);
        }
        node.recovery_hold = node.latency;
        node.recovery.snap(0.0);
        node.recovery_gain.snap(&node.recovery, wet_gain);
    } else if node.recovery_hold > 0 || node.recovery.target() < 1.0 || !node.recovery_gain.is_idle(&node.recovery) {
        for i in 0..frames {
            let own = if node.recovery_hold > 0 {
                node.recovery_hold -= 1;
                0.0
            } else {
                node.recovery.set_target(1.0);
                node.recovery_gain.next(&mut node.recovery, wet_gain)
            };
            left[i] *= own;
            if let Some(r) = right.as_deref_mut() {
                r[i] *= own;
            }
        }
    }
}

fn run_split(
    split: &mut SplitNode,
    modules: &mut [ModuleNode],
    scratch: &mut Scratch,
    stereo: bool,
    left: &mut [f32],
    mut right: Option<&mut [f32]>,
    keys: &KeyBus<'_>,
    offset: usize,
) {
    let frames = left.len();
    split.sum_left[..frames].fill(0.0);
    if stereo {
        split.sum_right[..frames].fill(0.0);
    }
    for lane in &mut split.lanes {
        lane.left[..frames].copy_from_slice(left);
        if let Some(r) = right.as_deref() {
            lane.right[..frames].copy_from_slice(r);
        }
        for &index in &lane.modules {
            if let Some(node) = modules.get_mut(index) {
                let lane_right = if stereo { Some(&mut lane.right[..frames]) } else { None };
                run_module(node, scratch, &mut lane.left[..frames], lane_right, keys, offset);
            }
        }
        if let Some(line) = lane.delays.get_mut(0) {
            line.process(&mut lane.left[..frames]);
        }
        if stereo {
            if let Some(line) = lane.delays.get_mut(1) {
                line.process(&mut lane.right[..frames]);
            }
        }
        for i in 0..frames {
            let gain = lane.mix_gain.next(&mut lane.mix_db, gain_or_silence);
            split.sum_left[i] += lane.left[i] * gain;
            if stereo {
                split.sum_right[i] += lane.right[i] * gain;
            }
        }
    }
    let mut bad = sanitize(&mut split.sum_left[..frames]);
    if stereo {
        bad += sanitize(&mut split.sum_right[..frames]);
    }
    split.non_finite += bad as u64;
    left.copy_from_slice(&split.sum_left[..frames]);
    if let Some(r) = right.as_deref_mut() {
        r.copy_from_slice(&split.sum_right[..frames]);
    }
}

impl Graph {
    /// One running module's share of the path: 0 when Off or exact, else its latency plus its own settle.
    fn item_settle(&self, module: usize, exact: &[bool]) -> u32 {
        match self.modules.get(module) {
            Some(node) if !exact.get(module).copied().unwrap_or(false) => {
                node.instance.as_ref().map_or(0, |m| node.latency.saturating_add(m.settle_samples()))
            }
            _ => 0,
        }
    }

    /// A split's share: its longest lane, each lane's modules plus its alignment pad (0 in an exact split).
    fn split_settle(&self, split: usize, exact: &[bool]) -> u32 {
        let Some(node) = self.splits.get(split) else { return 0 };
        let exact_split = exact.get(self.modules.len() + split).copied().unwrap_or(false);
        let latency = |lane: &LaneNode| {
            lane.modules.iter().filter_map(|m| self.modules.get(*m)).fold(0u32, |sum, m| sum.saturating_add(m.latency))
        };
        let longest = node.lanes.iter().map(latency).max().unwrap_or(0);
        node.lanes
            .iter()
            .map(|lane| {
                let pad = if exact_split { 0 } else { longest - latency(lane) };
                lane.modules.iter().fold(pad, |sum, m| sum.saturating_add(self.item_settle(*m, exact)))
            })
            .max()
            .unwrap_or(0)
    }

    fn run_block(&mut self, left: &mut [f32], mut right: Option<&mut [f32]>, keys: &KeyBus<'_>, offset: usize) {
        let Graph { stereo, items, modules, splits, scratch, .. } = self;
        for item in items.iter() {
            match *item {
                Item::Module(index) => {
                    if let Some(node) = modules.get_mut(index) {
                        run_module(node, scratch, &mut *left, right.as_deref_mut(), keys, offset);
                    }
                }
                Item::Split(index) => {
                    if let Some(split) = splits.get_mut(index) {
                        run_split(split, modules, scratch, *stereo, &mut *left, right.as_deref_mut(), keys, offset);
                    }
                }
            }
        }
    }
}

impl CompiledChain for Graph {
    fn latency_samples(&self) -> u32 {
        self.latency
    }

    fn settle_samples(&self) -> u32 {
        self.path_settle(&[])
    }

    /// The longest path, the same walk as latency: serial items add, a split takes its longest lane.
    fn path_settle(&self, exact: &[bool]) -> u32 {
        self.items.iter().fold(0u32, |sum, item| {
            let share = match *item {
                Item::Module(index) => self.item_settle(index, exact),
                Item::Split(index) => self.split_settle(index, exact),
            };
            sum.saturating_add(share)
        })
    }

    /// A layout that does not match the chain (mono audio on a stereo chain or the other way round, or two
    /// channels of different length) writes silence. Blocks longer than max_block run in pieces.
    fn process(&mut self, io: &mut ChainIo<'_>) {
        let frames = io.left.len();
        let mismatch = io.right.is_some() != self.stereo || io.right.as_deref().is_some_and(|r| r.len() != frames);
        if mismatch {
            io.left.fill(0.0);
            if let Some(r) = io.right.as_deref_mut() {
                r.fill(0.0);
            }
            return;
        }
        let mut start = 0;
        while start < frames {
            let end = (start + self.max_block).min(frames);
            let right = io.right.as_deref_mut().map(|r| &mut r[start..end]);
            self.run_block(&mut io.left[start..end], right, &io.keys, start);
            start = end;
        }
    }

    fn reset(&mut self) {
        for node in &mut self.modules {
            if let Some(instance) = node.instance.as_mut() {
                instance.reset();
            }
            for line in &mut node.dry_delays {
                line.reset();
            }
            node.wet.snap(node.wet.target());
            node.wet_gain.snap(&node.wet, wet_gain);
            node.recovery_hold = 0;
            node.recovery.snap(1.0);
            node.recovery_gain.snap(&node.recovery, wet_gain);
        }
        for split in &mut self.splits {
            for lane in &mut split.lanes {
                for line in &mut lane.delays {
                    line.reset();
                }
                lane.mix_db.snap(lane.mix_db.target());
                lane.mix_gain.snap(&lane.mix_db, gain_or_silence);
            }
        }
    }

    fn set_bypass(&mut self, module: usize, bypass: bool) {
        if let Some(node) = self.modules.get_mut(module) {
            if node.instance.is_some() {
                node.wet.set_target(if bypass { 0.0 } else { 1.0 });
            }
        }
    }

    fn set_param(&mut self, module: usize, param: usize, value: f32) {
        if let Some(node) = self.modules.get_mut(module) {
            if param < node.infos.len() {
                if let Some(instance) = node.instance.as_mut() {
                    let value = nearest_step(instance.param_steps(param), value);
                    instance.set_param(param, value);
                }
            }
        }
    }

    fn set_lane_mix(&mut self, split: usize, lane: usize, mix_db: f32) {
        if !mix_db.is_finite() {
            return;
        }
        if let Some(lane) = self.splits.get_mut(split).and_then(|s| s.lanes.get_mut(lane)) {
            lane.mix_db.set_target(clamp_mix(mix_db));
        }
    }

    fn module_count(&self) -> usize {
        self.modules.len()
    }

    fn meter(&self, module: usize) -> ModuleMeter {
        self.modules.get(module).map_or(ModuleMeter::NONE, |node| node.meter)
    }

    fn take_non_finite(&mut self) -> u64 {
        let modules: u64 = self.modules.iter_mut().map(|node| std::mem::take(&mut node.non_finite)).sum();
        let splits: u64 = self.splits.iter_mut().map(|split| std::mem::take(&mut split.non_finite)).sum();
        modules + splits
    }

    fn split_lane_counts(&self) -> Vec<usize> {
        self.splits.iter().map(|split| split.lanes.len()).collect()
    }

    /// Some(self) when every instance can be downcast for adopt_state (every built-in module); a chain holding a
    /// module that cannot takes no part in state transfer, so no carried module ever restarts behind an exact one.
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        let adopts = self.modules.iter().filter_map(|node| node.instance.as_ref()).all(|m| m.as_any().is_some());
        if adopts { Some(self) } else { None }
    }

    /// Goes through every pair and every exact split; false only when a copy for an exact one failed. A failed
    /// non-exact pair stays at reset (adopt_state is all or nothing; its dry delays are copied only after it).
    fn adopt_from(&mut self, old: &dyn CompiledChain, plan: &CarryPlan) -> bool {
        let Some(old) = old.as_any().and_then(|any| any.downcast_ref::<Graph>()) else { return false };
        let mut ok = true;
        for pair in &plan.modules {
            let (Some(to), Some(from)) = (self.modules.get_mut(pair.new), old.modules.get(pair.old)) else {
                ok &= !pair.exact;
                continue;
            };
            let copied = match (to.instance.as_mut(), from.instance.as_ref()) {
                (Some(instance), Some(source)) => {
                    instance.adopt_state(source.as_ref())
                        && to.dry_delays.len() == from.dry_delays.len()
                        && to.dry_delays.iter_mut().zip(&from.dry_delays).fold(true, |all, (t, f)| t.copy_from(f) && all)
                }
                _ => false,
            };
            ok &= copied || !pair.exact;
        }
        for &(old_split, new_split) in &plan.splits {
            let (Some(to), Some(from)) = (self.splits.get_mut(new_split), old.splits.get(old_split)) else {
                ok = false;
                continue;
            };
            let same = to.lanes.len() == from.lanes.len()
                && to.lanes.iter().zip(&from.lanes).all(|(t, f)| t.delays.len() == f.delays.len());
            let copied = same
                && to.lanes.iter_mut().zip(&from.lanes).fold(true, |all, (t, f)| {
                    t.delays.iter_mut().zip(&f.delays).fold(true, |lane, (line, source)| line.copy_from(source) && lane) && all
                });
            ok &= copied;
        }
        ok
    }

    fn module_index(&self, id: &str) -> Option<usize> {
        self.modules.iter().position(|node| node.id == id)
    }

    fn param_infos(&self, module: usize) -> &'static [ParamInfo] {
        self.modules.get(module).map_or(&[], |node| node.infos)
    }

    fn param_steps(&self, module: usize, param: usize) -> &'static [f32] {
        match self.modules.get(module).and_then(|node| node.instance.as_ref()) {
            Some(instance) if param < self.modules[module].infos.len() => instance.param_steps(param),
            _ => &[],
        }
    }

    fn param(&self, module: usize, param: usize) -> f32 {
        match self.modules.get(module).and_then(|node| node.instance.as_ref()) {
            Some(instance) if param < self.modules[module].infos.len() => instance.param(param),
            _ => 0.0,
        }
    }

    fn bypassed(&self, module: usize) -> bool {
        self.modules.get(module).is_some_and(|node| node.instance.is_some() && node.wet.target() == 0.0)
    }
}
