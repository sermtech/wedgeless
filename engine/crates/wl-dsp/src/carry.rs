//! State transfer: which modules of a running chain a new chain carries (dsp/CONTRACT.md, State transfer).
//! Pure, control thread.
use crate::model::{Activity, ChainItem, ChainSpec, ModuleSpec};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CarryPair {
    pub old: usize,
    pub new: usize,
    pub exact: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CarryPlan {
    /// Sorted by new module index (the position in ChainSpec::modules()).
    pub modules: Vec<CarryPair>,
    /// (old, new) split indexes (Split items in order) of every exact split, sorted by new.
    pub splits: Vec<(usize, usize)>,
}

impl CarryPlan {
    /// No pairs and no splits: the swap copies nothing.
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty() && self.splits.is_empty()
    }
}

/// One item of a running path: a running module (its module index) or a split (its split index).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Up {
    Module(usize),
    Split(usize),
}

struct Lane<'a> {
    id: &'a str,
    mix_db: f32,
    /// The lane's running modules, in order.
    modules: Vec<usize>,
}

struct Split<'a> {
    id: &'a str,
    /// Position among the running top-level items.
    position: usize,
    lanes: Vec<Lane<'a>>,
}

/// A spec indexed for carrying: every module by index, where each running module sits, and the splits.
struct Indexed<'a> {
    modules: Vec<&'a ModuleSpec>,
    /// The running top-level items in order.
    top: Vec<Up>,
    splits: Vec<Split<'a>>,
    /// Per module index: None for Off; else (split and lane, or None at top level, and its running position there).
    place: Vec<Option<(Option<(usize, usize)>, usize)>>,
    /// Every item in an order where upstream items come first: modules by index, each split after its lanes' modules.
    order: Vec<Up>,
}

fn running(module: &ModuleSpec) -> bool {
    module.activity != Activity::Off
}

fn index(spec: &ChainSpec) -> Indexed<'_> {
    let mut out = Indexed { modules: Vec::new(), top: Vec::new(), splits: Vec::new(), place: Vec::new(), order: Vec::new() };
    for item in &spec.items {
        match item {
            ChainItem::Module { module } => {
                let at = out.modules.len();
                out.modules.push(module);
                out.order.push(Up::Module(at));
                if running(module) {
                    out.place.push(Some((None, out.top.len())));
                    out.top.push(Up::Module(at));
                } else {
                    out.place.push(None);
                }
            }
            ChainItem::Split { id, lanes } => {
                let split = out.splits.len();
                let mut built = Vec::new();
                for (lane_index, lane) in lanes.iter().enumerate() {
                    let mut modules = Vec::new();
                    for module in &lane.modules {
                        let at = out.modules.len();
                        out.modules.push(module);
                        out.order.push(Up::Module(at));
                        if running(module) {
                            out.place.push(Some((Some((split, lane_index)), modules.len())));
                            modules.push(at);
                        } else {
                            out.place.push(None);
                        }
                    }
                    built.push(Lane { id: &lane.id, mix_db: lane.mix_db, modules });
                }
                out.splits.push(Split { id, position: out.top.len(), lanes: built });
                out.top.push(Up::Split(split));
                out.order.push(Up::Split(split));
            }
        }
    }
    out
}

impl Indexed<'_> {
    /// The running items upstream of a running module: the top-level items before it (or before its split), then
    /// the running modules before it in its lane.
    fn upstream(&self, module: usize) -> Vec<Up> {
        match self.place[module] {
            Some((None, position)) => self.top[..position].to_vec(),
            Some((Some((split, lane)), position)) => {
                let split = &self.splits[split];
                let mut up = self.top[..split.position].to_vec();
                up.extend(split.lanes[lane].modules[..position].iter().map(|m| Up::Module(*m)));
                up
            }
            None => Vec::new(),
        }
    }
}

fn same_instance(a: &ModuleSpec, b: &ModuleSpec) -> bool {
    a.id == b.id
        && a.type_id == b.type_id
        && a.type_version == b.type_version
        && a.flavor == b.flavor
        && a.source == b.source
        && a.stereo == b.stereo
}

struct Planner<'a> {
    old: Indexed<'a>,
    new: Indexed<'a>,
    /// Per new module index: the paired old module index.
    pair: Vec<Option<usize>>,
    /// Per new module index, filled in index order: exact or not.
    exact: Vec<bool>,
    /// Per new split index, filled in item order: the old split it is an exact split of.
    exact_split: Vec<Option<usize>>,
}

impl Planner<'_> {
    /// Item by item: a module item is exact and paired with the old item; a split item is an exact split of it.
    fn matches(&self, new: &[Up], old: &[Up]) -> bool {
        new.len() == old.len()
            && new.iter().zip(old).all(|(n, o)| match (*n, *o) {
                (Up::Module(n), Up::Module(o)) => self.exact[n] && self.pair[n] == Some(o),
                (Up::Split(n), Up::Split(o)) => self.exact_split[n] == Some(o),
                _ => false,
            })
    }

    fn module_exact(&self, new: usize) -> bool {
        let Some(old) = self.pair[new] else { return false };
        *self.new.modules[new] == *self.old.modules[old] && self.matches(&self.new.upstream(new), &self.old.upstream(old))
    }

    /// An exact split of the old split with the same id: its own upstream matches, and the same lanes in the same
    /// order by id, each with the same mix and the same running modules, each exact and paired with the old lane's.
    fn split_exact(&self, new: usize) -> Option<usize> {
        let split = &self.new.splits[new];
        let old = self.old.splits.iter().position(|s| s.id == split.id)?;
        let before = &self.old.splits[old];
        let upstream = self.matches(&self.new.top[..split.position], &self.old.top[..before.position]);
        let lanes = split.lanes.len() == before.lanes.len()
            && split.lanes.iter().zip(&before.lanes).all(|(n, o)| {
                n.id == o.id
                    && n.mix_db == o.mix_db
                    && n.modules.len() == o.modules.len()
                    && n.modules.iter().zip(&o.modules).all(|(n, o)| self.exact[*n] && self.pair[*n] == Some(*o))
            });
        (upstream && lanes).then_some(old)
    }
}

/// Pure, control thread. The pairs of modules the new chain carries from the old one, and its exact splits.
pub fn carry_plan(old: &ChainSpec, new: &ChainSpec) -> CarryPlan {
    let old = index(old);
    let new = index(new);
    let pair = new
        .modules
        .iter()
        .enumerate()
        .map(|(n, m)| {
            new.place[n]?;
            (0..old.modules.len()).find(|o| old.place[*o].is_some() && same_instance(old.modules[*o], m))
        })
        .collect();
    let count = new.modules.len();
    let splits = new.splits.len();
    let mut planner = Planner { old, new, pair, exact: vec![false; count], exact_split: vec![None; splits] };
    // Upstream items always come first, so each item's exactness reads only items already decided.
    for step in planner.new.order.clone() {
        match step {
            Up::Module(module) => planner.exact[module] = planner.module_exact(module),
            Up::Split(split) => planner.exact_split[split] = planner.split_exact(split),
        }
    }
    let modules = (0..count)
        .filter_map(|n| planner.pair[n].map(|old| CarryPair { old, new: n, exact: planner.exact[n] }))
        .collect();
    let splits = (0..splits).filter_map(|n| planner.exact_split[n].map(|old| (old, n))).collect();
    CarryPlan { modules, splits }
}
