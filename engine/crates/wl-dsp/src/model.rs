//! The saved form of a chain (JSON, schema 1). Types only; rules are in `validate.rs`.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SCHEMA_VERSION: u32 = 1;
pub const MIN_LANES: usize = 2;
pub const MAX_LANES: usize = 4;
pub const MAX_KEYS: usize = 1;
pub const MAX_MODULES_PER_CHAIN: usize = 32;
pub const MAX_LANE_MIX_DB: f32 = 12.0;
/// At or below this a lane is silent.
pub const MIN_LANE_MIX_DB: f32 = -90.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Live,
    Record,
}

/// Where the chain sits. An effects return can absorb more latency than an insert.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathKind {
    Insert,
    Return,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StereoMode {
    Linked,
    DualMono,
    MidSide,
}

/// Bypassed keeps running and keeps its latency. Off is not processed and adds no latency.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Active,
    Bypassed,
    Off,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModuleSource {
    Internal,
    Board { board: String },
    Plugin { format: String, vendor: String, version: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ParamValue {
    Number(f64),
    Flag(bool),
    Text(String),
}

pub type ParamMap = BTreeMap<String, ParamValue>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KeyRef {
    Own,
    /// Zero-based engine channel index.
    Channel { channel: usize },
    Group { group: String },
}

/// Stored as a list so weighted multi-key can come later. Schema 1 allows at most one entry, weight 1.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeySource {
    pub source: KeyRef,
    pub weight: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleSpec {
    /// Unique inside its chain.
    pub id: String,
    pub type_id: String,
    pub type_version: u32,
    pub flavor: Option<String>,
    pub source: ModuleSource,
    pub activity: Activity,
    pub stereo: StereoMode,
    pub params: ParamMap,
    pub key: Vec<KeySource>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneSpec {
    pub id: String,
    pub name: String,
    pub mix_db: f32,
    /// May be empty: a clean parallel path. Internal modules only.
    pub modules: Vec<ModuleSpec>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChainItem {
    Module { module: ModuleSpec },
    Split { id: String, lanes: Vec<LaneSpec> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainSpec {
    pub schema: u32,
    pub name: String,
    pub profile: Profile,
    pub path: PathKind,
    pub items: Vec<ChainItem>,
}

impl ChainSpec {
    /// An empty chain: it passes audio unchanged.
    pub fn empty(name: &str) -> Self {
        Self { schema: SCHEMA_VERSION, name: name.to_string(), profile: Profile::Live, path: PathKind::Insert, items: Vec::new() }
    }

    /// Module items in signal order, lanes included, Off modules included.
    pub fn modules(&self) -> Vec<&ModuleSpec> {
        let mut out = Vec::new();
        for item in &self.items {
            match item {
                ChainItem::Module { module } => out.push(module),
                ChainItem::Split { lanes, .. } => {
                    for lane in lanes {
                        out.extend(lane.modules.iter());
                    }
                }
            }
        }
        out
    }
}
