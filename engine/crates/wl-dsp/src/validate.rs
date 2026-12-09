//! Chain rules and JSON save/load. Rules: dsp/CONTRACT.md, "Model and validation".
use crate::chain::CompileContext;
use crate::error::DspError;
use crate::model::{
    ChainItem, ChainSpec, KeyRef, ModuleSource, ModuleSpec, ParamValue, StereoMode, MAX_KEYS, MAX_LANES, MAX_LANE_MIX_DB,
    MAX_MODULES_PER_CHAIN, MIN_LANES, SCHEMA_VERSION,
};

/// Linked stereo only, with no key, in every chain: mid/side or dual-mono limiting cannot hold the ceiling in L/R.
const LIMITER_TYPE: &str = "limiter";
use std::collections::BTreeSet;

/// The serde spelling of a stereo mode, for messages.
pub(crate) fn stereo_name(mode: StereoMode) -> &'static str {
    match mode {
        StereoMode::Linked => "linked",
        StereoMode::DualMono => "dual_mono",
        StereoMode::MidSide => "mid_side",
    }
}

struct Check<'a> {
    context: Option<&'a CompileContext>,
    problems: Vec<String>,
    module_ids: BTreeSet<String>,
    split_ids: BTreeSet<String>,
    modules: usize,
}

impl Check<'_> {
    fn module(&mut self, m: &ModuleSpec, in_lane: bool) {
        self.modules += 1;
        let who = format!("module {:?}", m.id);
        if m.id.is_empty() {
            self.problems.push("a module has an empty id".to_string());
        } else if !self.module_ids.insert(m.id.clone()) {
            self.problems.push(format!("{who}: duplicate module id"));
        }
        if m.type_id.is_empty() {
            self.problems.push(format!("{who}: empty type_id"));
        }
        if in_lane && m.source != ModuleSource::Internal {
            self.problems.push(format!("{who}: a lane holds internal modules only"));
        }
        for (name, value) in &m.params {
            if let ParamValue::Number(n) = value {
                if !n.is_finite() || !(*n as f32).is_finite() {
                    self.problems.push(format!("{who}: parameter {name:?} is not a finite number"));
                }
            }
        }
        if self.context.is_some_and(|ctx| ctx.channels == 1) && m.stereo != StereoMode::Linked {
            self.problems.push(format!("{who}: a mono strip needs stereo linked, not {}", stereo_name(m.stereo)));
        }
        if m.type_id == LIMITER_TYPE {
            if m.stereo != StereoMode::Linked {
                self.problems.push(format!("{who}: a limiter must be stereo linked, not {:?}", m.stereo));
            }
            if !m.key.is_empty() {
                self.problems.push(format!("{who}: a limiter takes no key"));
            }
        }
        if m.key.len() > MAX_KEYS {
            self.problems.push(format!("{who}: {} keys, at most {MAX_KEYS} allowed", m.key.len()));
        }
        for k in &m.key {
            if k.weight != 1.0 {
                self.problems.push(format!("{who}: key weight must be exactly 1.0, got {}", k.weight));
            }
            self.key_ref(&who, &k.source);
        }
    }

    fn key_ref(&mut self, who: &str, key: &KeyRef) {
        let Some(ctx) = self.context else { return };
        match key {
            KeyRef::Own => {}
            KeyRef::Channel { channel } => {
                if *channel >= ctx.engine_channels {
                    self.problems.push(format!(
                        "{who}: key channel {channel} does not exist ({} channels)",
                        ctx.engine_channels
                    ));
                }
            }
            KeyRef::Group { group } => match ctx.groups.get(group) {
                None => self.problems.push(format!("{who}: key group {group:?} does not exist")),
                Some(members) if members.is_empty() => {
                    self.problems.push(format!("{who}: key group {group:?} is empty"));
                }
                Some(members) => {
                    for member in members.iter().filter(|c| **c >= ctx.engine_channels) {
                        self.problems.push(format!(
                            "{who}: key group {group:?} has member {member} outside the {} channels",
                            ctx.engine_channels
                        ));
                    }
                }
            },
        }
    }
}

/// A BadValue error naming what was wrong and the value it had.
pub(crate) fn bad(what: &str, value: impl std::fmt::Display) -> DspError {
    DspError::BadValue { what: what.to_string(), value: value.to_string() }
}

pub fn validate_chain(spec: &ChainSpec, context: Option<&CompileContext>) -> Result<(), DspError> {
    let mut c = Check {
        context,
        problems: Vec::new(),
        module_ids: BTreeSet::new(),
        split_ids: BTreeSet::new(),
        modules: 0,
    };
    if spec.schema != SCHEMA_VERSION {
        c.problems.push(format!("schema {} is not supported, expected {SCHEMA_VERSION}", spec.schema));
    }
    if spec.name.is_empty() {
        c.problems.push("chain name is empty".to_string());
    }
    for item in &spec.items {
        match item {
            ChainItem::Module { module } => c.module(module, false),
            ChainItem::Split { id, lanes } => {
                let who = format!("split {id:?}");
                if id.is_empty() {
                    c.problems.push("a split has an empty id".to_string());
                } else if !c.split_ids.insert(id.clone()) {
                    c.problems.push(format!("{who}: duplicate split id"));
                }
                if !(MIN_LANES..=MAX_LANES).contains(&lanes.len()) {
                    c.problems.push(format!(
                        "{who}: {} lanes, needs {MIN_LANES} to {MAX_LANES}",
                        lanes.len()
                    ));
                }
                let mut lane_ids = BTreeSet::new();
                for lane in lanes {
                    let lane_who = format!("{who} lane {:?}", lane.id);
                    if lane.id.is_empty() {
                        c.problems.push(format!("{who}: a lane has an empty id"));
                    } else if !lane_ids.insert(lane.id.as_str()) {
                        c.problems.push(format!("{lane_who}: duplicate lane id"));
                    }
                    if !lane.mix_db.is_finite() || lane.mix_db > MAX_LANE_MIX_DB {
                        c.problems.push(format!(
                            "{lane_who}: mix_db {} must be finite and at most {MAX_LANE_MIX_DB}",
                            lane.mix_db
                        ));
                    }
                    for m in &lane.modules {
                        c.module(m, true);
                    }
                }
            }
        }
    }
    if c.modules > MAX_MODULES_PER_CHAIN {
        c.problems.push(format!("{} modules, at most {MAX_MODULES_PER_CHAIN} allowed", c.modules));
    }
    if c.problems.is_empty() {
        Ok(())
    } else {
        Err(DspError::InvalidSpec(c.problems))
    }
}

pub fn chain_to_json(spec: &ChainSpec) -> Result<String, DspError> {
    validate_chain(spec, None)?;
    serde_json::to_string_pretty(spec).map_err(|e| DspError::InvalidSpec(vec![format!("cannot write JSON: {e}")]))
}

pub fn chain_from_json(text: &str) -> Result<ChainSpec, DspError> {
    let spec: ChainSpec =
        serde_json::from_str(text).map_err(|e| DspError::InvalidSpec(vec![format!("cannot read JSON: {e}")]))?;
    validate_chain(&spec, None)?;
    Ok(spec)
}
