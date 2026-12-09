//! The chain graph through the public API (dsp/CONTRACT.md, Graph).
use wl_dsp::chain::{ChainCompiler, ChainIo, CompileContext, CompiledChain, KeyBus};
use wl_dsp::delay::DelayLine;
use wl_dsp::error::DspError;
use wl_dsp::graph::{BYPASS_FADE_MS, GraphCompiler, LANE_MIX_RAMP_MS};
use wl_dsp::module::{MAX_CHAIN_LATENCY, MAX_MODULE_LATENCY};
use wl_dsp::model::{
    Activity, ChainItem, ChainSpec, KeyRef, KeySource, LaneSpec, ModuleSource, ModuleSpec, ParamMap, ParamValue,
    StereoMode,
};
use wl_dsp::module::{ALL_STEREO_MODES, BlockIo, KeyInput, Module, ModuleMeter, ParamInfo, ProcessConfig, Registry};
use wl_dsp::modules::register_builtin;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::thread::LocalKey;

// ---- counting allocator: counts allocations and frees of the calling thread only ----

struct Counting;

thread_local! {
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
    static FREES: Cell<usize> = const { Cell::new(0) };
}

fn bump(counter: &'static LocalKey<Cell<usize>>) {
    let _ = counter.try_with(|c| c.set(c.get() + 1));
}

// SAFETY: every call is forwarded unchanged to the system allocator; the counters are plain thread-local cells.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump(&ALLOCS);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        bump(&FREES);
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump(&ALLOCS);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

// ---- test modules, all through the public Module trait ----

#[derive(Clone, Debug, PartialEq)]
enum Seen {
    Own,
    Ext(Vec<f32>),
    Lost,
}

thread_local! {
    static SEEN: RefCell<Vec<Seen>> = const { RefCell::new(Vec::new()) };
    static INSTANCES: RefCell<Vec<(usize, StereoMode)>> = const { RefCell::new(Vec::new()) };
    static TAGS: Cell<usize> = const { Cell::new(0) };
    static PROCESSED: Cell<usize> = const { Cell::new(0) };
    static RESETS: Cell<usize> = const { Cell::new(0) };
    static INPUTS: RefCell<Vec<f32>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone, Copy)]
enum Kind {
    /// Same function on every sample.
    Map(fn(f32) -> f32),
    /// A pure delay of n samples, then times mult.
    Lat { n: usize, mult: f32 },
    /// Instance 0 doubles, instance 1 halves, instance 2 doubles again.
    Tag(usize),
    /// Gain 1 - 0.5 * env; env jumps up to the key and releases 0.001 per sample. A lost key reads as silence.
    Ducker,
    /// Records the key it is given.
    KeyRec,
    /// One-pole low-pass on the left channel with state in env; use on mono instances.
    Pole,
    /// Like Pole, but its state becomes NaN once, on the first block (the flag survives reset).
    PoleNan,
    /// Writes one NaN into the first sample of the first block only.
    NanOnce,
    /// Fills every channel with infinity.
    Blowup,
    /// Records the first left sample of every block it gets.
    InRec,
    /// Fills every channel with infinity when the first left sample of the block is above 0.3.
    BlowLoud,
    /// A pure delay of n samples that writes one NaN into output sample 40 of the first block only.
    LatNan(usize),
    /// Fills the right channel only with infinity.
    BlowRight,
    /// Passes audio; its meter reports the blocks processed so far as gr_now_db[0] and gr_max_db[0].
    Metered,
}

struct TestModule {
    kind: Kind,
    lines: Vec<DelayLine>,
    env: f32,
    fired: bool,
    blocks: u32,
}

fn make(kind: Kind) -> Box<dyn Module> {
    Box::new(TestModule { kind, lines: Vec::new(), env: 0.0, fired: false, blocks: 0 })
}

impl Module for TestModule {
    fn prepare(&mut self, config: &ProcessConfig) -> Result<(), DspError> {
        INSTANCES.with(|i| i.borrow_mut().push((config.channels, config.stereo)));
        let delay = match self.kind {
            Kind::Lat { n, .. } | Kind::LatNan(n) => Some(n),
            _ => None,
        };
        if let Some(n) = delay {
            self.lines = (0..config.channels)
                .map(|_| {
                    let mut line = DelayLine::new(n);
                    line.set_delay(n);
                    line
                })
                .collect();
        }
        Ok(())
    }
    fn latency_samples(&self) -> u32 {
        match self.kind {
            Kind::Lat { n, .. } | Kind::LatNan(n) => n as u32,
            _ => 0,
        }
    }
    fn reset(&mut self) {
        RESETS.with(|r| r.set(r.get() + 1));
        for line in &mut self.lines {
            line.reset();
        }
        self.env = 0.0;
    }
    fn params(&self) -> &'static [ParamInfo] {
        &[]
    }
    fn set_param(&mut self, _index: usize, _value: f32) {}
    fn param(&self, _index: usize) -> f32 {
        0.0
    }
    fn process(&mut self, io: &mut BlockIo<'_>) {
        match self.kind {
            Kind::Map(f) => {
                for s in io.left.iter_mut() {
                    *s = f(*s);
                }
                if let Some(r) = io.right.as_deref_mut() {
                    for s in r.iter_mut() {
                        *s = f(*s);
                    }
                }
            }
            Kind::Lat { mult, .. } => {
                PROCESSED.with(|p| p.set(p.get() + 1));
                self.lines[0].process(io.left);
                for s in io.left.iter_mut() {
                    *s *= mult;
                }
                if let Some(r) = io.right.as_deref_mut() {
                    self.lines[1].process(r);
                    for s in r.iter_mut() {
                        *s *= mult;
                    }
                }
            }
            Kind::Tag(index) => {
                let m = if index % 2 == 0 { 2.0 } else { 0.5 };
                for s in io.left.iter_mut() {
                    *s *= m;
                }
                if let Some(r) = io.right.as_deref_mut() {
                    for s in r.iter_mut() {
                        *s *= m;
                    }
                }
            }
            Kind::Ducker => {
                for i in 0..io.left.len() {
                    let k = match io.key {
                        KeyInput::External(s) => s[i].abs(),
                        KeyInput::Own => io.left[i].abs(),
                        KeyInput::Lost => 0.0,
                    };
                    self.env = if k > self.env { k } else { (self.env - 0.001).max(k) };
                    let gain = 1.0 - 0.5 * self.env;
                    io.left[i] *= gain;
                    if let Some(r) = io.right.as_deref_mut() {
                        r[i] *= gain;
                    }
                }
            }
            Kind::Pole | Kind::PoleNan => {
                if matches!(self.kind, Kind::PoleNan) && !self.fired {
                    self.fired = true;
                    self.env = f32::NAN;
                }
                for s in io.left.iter_mut() {
                    self.env += 0.5 * (*s - self.env);
                    *s = self.env;
                }
            }
            Kind::NanOnce => {
                if !self.fired {
                    self.fired = true;
                    io.left[0] = f32::NAN;
                }
            }
            Kind::Blowup => {
                io.left.fill(f32::INFINITY);
                if let Some(r) = io.right.as_deref_mut() {
                    r.fill(f32::INFINITY);
                }
            }
            Kind::BlowLoud => {
                if io.left[0].abs() > 0.3 {
                    io.left.fill(f32::INFINITY);
                    if let Some(r) = io.right.as_deref_mut() {
                        r.fill(f32::INFINITY);
                    }
                }
            }
            Kind::LatNan(_) => {
                self.lines[0].process(io.left);
                if !self.fired {
                    self.fired = true;
                    io.left[40] = f32::NAN;
                }
            }
            Kind::InRec => INPUTS.with(|v| v.borrow_mut().push(io.left[0])),
            Kind::BlowRight => {
                if let Some(r) = io.right.as_deref_mut() {
                    r.fill(f32::INFINITY);
                }
            }
            Kind::Metered => self.blocks += 1,
            Kind::KeyRec => {
                let seen = match io.key {
                    KeyInput::Own => Seen::Own,
                    KeyInput::External(s) => Seen::Ext(s.to_vec()),
                    KeyInput::Lost => Seen::Lost,
                };
                SEEN.with(|s| s.borrow_mut().push(seen));
            }
        }
    }
    fn save_state(&self) -> ParamMap {
        ParamMap::new()
    }
    fn load_state(&mut self, state: &ParamMap) -> Result<(), DspError> {
        match state.keys().next() {
            None => Ok(()),
            Some(name) => Err(DspError::UnknownParam { module: "test".to_string(), param: name.clone() }),
        }
    }
    fn stereo_modes(&self) -> &'static [StereoMode] {
        &ALL_STEREO_MODES
    }
    fn meter(&mut self) -> ModuleMeter {
        match self.kind {
            Kind::Metered => {
                let blocks = self.blocks as f32;
                ModuleMeter { components: 1, gr_max_db: [blocks, 0.0], gr_now_db: [blocks, 0.0], level: 0.5, state: [2, 0], events: 1 }
            }
            _ => ModuleMeter::NONE,
        }
    }
}

fn registry() -> Registry {
    let mut r = Registry::new();
    register_builtin(&mut r);
    r.register("plus1", || make(Kind::Map(|x| x + 1.0)));
    r.register("times2", || make(Kind::Map(|x| x * 2.0)));
    r.register("lat32", || make(Kind::Lat { n: 32, mult: 1.0 }));
    r.register("lat40", || make(Kind::Lat { n: 40, mult: 1.0 }));
    r.register("lat100", || make(Kind::Lat { n: 100, mult: 1.0 }));
    r.register("lat32m2", || make(Kind::Lat { n: 32, mult: 2.0 }));
    r.register("tag", || {
        let index = TAGS.with(|t| {
            let v = t.get();
            t.set(v + 1);
            v
        });
        make(Kind::Tag(index))
    });
    r.register("ducker", || make(Kind::Ducker));
    r.register("keyrec", || make(Kind::KeyRec));
    r.register("pole", || make(Kind::Pole));
    r.register("polenan", || make(Kind::PoleNan));
    r.register("nanonce", || make(Kind::NanOnce));
    r.register("blowup", || make(Kind::Blowup));
    r.register("inrec", || make(Kind::InRec));
    r.register("blowloud", || make(Kind::BlowLoud));
    r.register("lat32nan", || make(Kind::LatNan(32)));
    r.register("blowright", || make(Kind::BlowRight));
    r.register("metered", || make(Kind::Metered));
    r.register("lat96000", || make(Kind::Lat { n: 96_000, mult: 1.0 }));
    r.register("lat96001", || make(Kind::Lat { n: 96_001, mult: 1.0 }));
    r
}

// ---- helpers ----

const SR: u32 = 48_000;
const MAXB: usize = 128;

fn ctx(channels: usize) -> CompileContext {
    let mut groups = BTreeMap::new();
    groups.insert("g".to_string(), vec![1, 2, 3]);
    CompileContext { sample_rate: SR, max_block: MAXB, channels, engine_channels: 4, own_channel: 0, groups, fx: false }
}

fn compile(spec: &ChainSpec, context: &CompileContext) -> Result<Box<dyn CompiledChain>, DspError> {
    GraphCompiler::new(registry()).compile(spec, context)
}

fn module(id: &str, type_id: &str) -> ModuleSpec {
    ModuleSpec {
        id: id.to_string(),
        type_id: type_id.to_string(),
        type_version: 1,
        flavor: None,
        source: ModuleSource::Internal,
        activity: Activity::Active,
        stereo: StereoMode::Linked,
        params: ParamMap::new(),
        key: Vec::new(),
    }
}

fn with_activity(mut m: ModuleSpec, activity: Activity) -> ModuleSpec {
    m.activity = activity;
    m
}

fn with_stereo(mut m: ModuleSpec, stereo: StereoMode) -> ModuleSpec {
    m.stereo = stereo;
    m
}

fn with_key(mut m: ModuleSpec, source: KeyRef) -> ModuleSpec {
    m.key = vec![KeySource { source, weight: 1.0 }];
    m
}

fn item(m: ModuleSpec) -> ChainItem {
    ChainItem::Module { module: m }
}

fn lane(id: &str, mix_db: f32, modules: Vec<ModuleSpec>) -> LaneSpec {
    LaneSpec { id: id.to_string(), name: id.to_string(), mix_db, modules }
}

fn split(id: &str, lanes: Vec<LaneSpec>) -> ChainItem {
    ChainItem::Split { id: id.to_string(), lanes }
}

fn spec(items: Vec<ChainItem>) -> ChainSpec {
    let mut s = ChainSpec::empty("test");
    s.items = items;
    s
}

fn noise(n: usize, seed: u32) -> Vec<f32> {
    let mut s = seed;
    (0..n)
        .map(|_| {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (s >> 8) as f32 / 8_388_608.0 - 1.0
        })
        .collect()
}

/// Processes in blocks of block frames. keys is one entry per engine channel, each as long as the audio.
fn run(chain: &mut dyn CompiledChain, left: &mut [f32], mut right: Option<&mut [f32]>, keys: &[Option<&[f32]>], block: usize) {
    let total = left.len();
    let mut start = 0;
    while start < total {
        let end = (start + block).min(total);
        let bus: Vec<Option<&[f32]>> = keys.iter().map(|k| k.map(|s| &s[start..end])).collect();
        let mut io = ChainIo {
            left: &mut left[start..end],
            right: right.as_deref_mut().map(|r| &mut r[start..end]),
            keys: KeyBus { channels: &bus },
        };
        chain.process(&mut io);
        start = end;
    }
}

fn run_mono(chain: &mut dyn CompiledChain, audio: &mut [f32]) {
    run(chain, audio, None, &[], MAXB);
}

fn run_stereo(chain: &mut dyn CompiledChain, left: &mut [f32], right: &mut [f32]) {
    run(chain, left, Some(right), &[], MAXB);
}

fn lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn max_step(audio: &[f32]) -> f32 {
    audio.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
}

fn assert_close(a: &[f32], b: &[f32], tol: f32) {
    assert_eq!(a.len(), b.len());
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        assert!((x - y).abs() <= tol, "sample {i}: {x} vs {y}");
    }
}

fn seen() -> Vec<Seen> {
    SEEN.with(|s| s.borrow().clone())
}

fn clear_probes() {
    SEEN.with(|s| s.borrow_mut().clear());
    INSTANCES.with(|s| s.borrow_mut().clear());
    TAGS.with(|t| t.set(0));
    PROCESSED.with(|p| p.set(0));
    RESETS.with(|r| r.set(0));
    INPUTS.with(|v| v.borrow_mut().clear());
}

// ---- order, empty, Off ----

#[test]
fn an_empty_chain_nulls_against_the_input_on_mono_and_stereo() {
    for channels in [1, 2] {
        let mut chain = compile(&spec(vec![]), &ctx(channels)).unwrap();
        assert_eq!(chain.latency_samples(), 0);
        let (x, y) = (noise(1000, 1), noise(1000, 2));
        let (mut l, mut r) = (x.clone(), y.clone());
        run(&mut *chain, &mut l, if channels == 2 { Some(&mut r[..]) } else { None }, &[], 100);
        assert_eq!(l, x);
        if channels == 2 {
            assert_eq!(r, y);
        }
    }
}

#[test]
fn modules_run_in_item_order() {
    let x = noise(400, 3);
    let mut a = x.clone();
    let mut chain = compile(&spec(vec![item(module("p", "plus1")), item(module("t", "times2"))]), &ctx(1)).unwrap();
    run_mono(&mut *chain, &mut a);
    assert_eq!(a, x.iter().map(|v| (v + 1.0) * 2.0).collect::<Vec<_>>());
    let mut b = x.clone();
    let mut chain = compile(&spec(vec![item(module("t", "times2")), item(module("p", "plus1"))]), &ctx(1)).unwrap();
    run_mono(&mut *chain, &mut b);
    assert_eq!(b, x.iter().map(|v| v * 2.0 + 1.0).collect::<Vec<_>>());
}

#[test]
fn an_off_module_is_not_created_adds_no_latency_and_keeps_its_index() {
    clear_probes();
    let mut off_params = module("off_unknown", "no_such_type");
    off_params.params.insert("whatever".to_string(), ParamValue::Number(1.0));
    let mut off_board = with_activity(module("off_board", "lat100"), Activity::Off);
    off_board.source = ModuleSource::Board { board: "x".to_string() };
    let items = vec![
        item(with_activity(off_params, Activity::Off)),
        item(with_activity(module("off_lat", "lat100"), Activity::Off)),
        item(off_board),
        item(module("g", "gain")),
    ];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    assert!(INSTANCES.with(|i| i.borrow().is_empty()), "an Off module must not be created");
    assert_eq!(chain.latency_samples(), 0);
    assert_eq!(chain.module_index("off_unknown"), Some(0));
    assert_eq!(chain.module_index("off_lat"), Some(1));
    assert_eq!(chain.module_index("off_board"), Some(2));
    assert_eq!(chain.module_index("g"), Some(3));
    assert!(chain.param_infos(0).is_empty());
    assert!(chain.param_infos(2).is_empty());
    assert_eq!(chain.param_infos(3).len(), 1);
    chain.set_bypass(1, true);
    chain.set_param(1, 0, 5.0);
    let x = noise(500, 4);
    let mut a = x.clone();
    run_mono(&mut *chain, &mut a);
    assert_eq!(a, x);
    assert_eq!(PROCESSED.with(|p| p.get()), 0);
}

#[test]
fn a_module_that_is_not_off_must_exist() {
    let err = compile(&spec(vec![item(module("m", "no_such_type"))]), &ctx(1)).err().unwrap();
    assert_eq!(err, DspError::UnknownModuleType("no_such_type".to_string()));
}

// ---- compile errors ----

#[test]
fn board_and_plugin_sources_are_refused_unless_off() {
    let mut board = module("b", "gain");
    board.source = ModuleSource::Board { board: "desk".to_string() };
    let mut plugin = module("p", "gain");
    plugin.source =
        ModuleSource::Plugin { format: "vst3".to_string(), vendor: "v".to_string(), version: "1".to_string() };
    for (m, id) in [(board, "b"), (plugin, "p")] {
        let err = compile(&spec(vec![item(m.clone())]), &ctx(1)).err().unwrap();
        assert!(matches!(&err, DspError::UnsupportedSource { module, .. } if module == id), "{err:?}");
        let off = with_activity(m, Activity::Off);
        assert!(compile(&spec(vec![item(off)]), &ctx(1)).is_ok());
    }
}

#[test]
fn a_lane_refuses_a_board_source_even_when_off() {
    let mut board = with_activity(module("b", "gain"), Activity::Off);
    board.source = ModuleSource::Board { board: "desk".to_string() };
    let items = vec![split("s", vec![lane("a", 0.0, vec![board]), lane("b", 0.0, vec![])])];
    let err = compile(&spec(items), &ctx(1)).err().unwrap();
    assert!(matches!(err, DspError::InvalidSpec(_)));
}

#[test]
fn compile_validates_the_chain_against_the_context_first() {
    let dup = spec(vec![item(module("a", "gain")), item(module("a", "gain"))]);
    assert!(matches!(compile(&dup, &ctx(1)).err().unwrap(), DspError::InvalidSpec(_)));
    let key_out = spec(vec![item(with_key(module("a", "keyrec"), KeyRef::Channel { channel: 4 }))]);
    assert!(matches!(compile(&key_out, &ctx(1)).err().unwrap(), DspError::InvalidSpec(_)));
    let key_group = spec(vec![item(with_key(module("a", "keyrec"), KeyRef::Group { group: "nope".to_string() }))]);
    assert!(matches!(compile(&key_group, &ctx(1)).err().unwrap(), DspError::InvalidSpec(_)));
}

#[test]
fn a_bad_context_is_refused() {
    let empty = spec(vec![]);
    let mut c = ctx(1);
    c.sample_rate = 0;
    assert!(matches!(compile(&empty, &c).err().unwrap(), DspError::BadValue { .. }));
    for channels in [0, 3] {
        assert!(matches!(compile(&empty, &ctx(channels)).err().unwrap(), DspError::BadValue { .. }));
    }
    for max_block in [0, 1025] {
        let mut c = ctx(1);
        c.max_block = max_block;
        assert!(matches!(compile(&empty, &c).err().unwrap(), DspError::BadValue { .. }));
    }
}

#[test]
fn a_module_that_rejects_its_params_fails_the_compile() {
    let mut m = module("g", "gain");
    m.params.insert("nope".to_string(), ParamValue::Number(1.0));
    let err = compile(&spec(vec![item(m)]), &ctx(1)).err().unwrap();
    assert_eq!(err, DspError::UnknownParam { module: "gain".to_string(), param: "nope".to_string() });
}

#[test]
fn spec_params_apply_with_no_ramp_and_missing_params_keep_defaults() {
    let mut m = module("g", "gain");
    m.params.insert("gain_db".to_string(), ParamValue::Number(-20.0));
    let mut chain = compile(&spec(vec![item(m), item(module("plain", "gain"))]), &ctx(1)).unwrap();
    let mut a = vec![1.0f32; 64];
    run_mono(&mut *chain, &mut a);
    assert!(a.iter().all(|v| *v == lin(-20.0)), "first sample must already be at -20 dB");
}

// ---- Bypass ----

#[test]
fn a_bypassed_module_keeps_its_latency_runs_and_outputs_the_delayed_dry_signal() {
    clear_probes();
    let items = vec![item(with_activity(module("m", "lat32m2"), Activity::Bypassed))];
    let mut chain = compile(&spec(items), &ctx(2)).unwrap();
    assert_eq!(chain.latency_samples(), 32);
    let (x, y) = (noise(2048, 5), noise(2048, 6));
    let (mut l, mut r) = (x.clone(), y.clone());
    run_stereo(&mut *chain, &mut l, &mut r);
    assert_eq!(PROCESSED.with(|p| p.get()), 16, "the bypassed module still processes every block");
    assert!(l[..32].iter().chain(&r[..32]).all(|v| *v == 0.0));
    assert_eq!(&l[32..], &x[..2048 - 32]);
    assert_eq!(&r[32..], &y[..2048 - 32]);
}

#[test]
fn toggling_bypass_fades_without_a_click_and_lands_exactly_both_ways() {
    let mut chain = compile(&spec(vec![item(module("m", "times2"))]), &ctx(1)).unwrap();
    let mut a = vec![1.0f32; 1024];
    run_mono(&mut *chain, &mut a);
    assert!(a.iter().all(|v| *v == 2.0));
    chain.set_bypass(0, true);
    let mut b = vec![1.0f32; 1024];
    run_mono(&mut *chain, &mut b);
    let fade = (SR as f32 * BYPASS_FADE_MS / 1000.0) as usize;
    assert!(b[0] > 1.99, "starts at the wet level");
    assert!(max_step(&b) < 0.005, "step {}", max_step(&b));
    assert!(b.windows(2).all(|w| w[1] <= w[0]), "monotone fade");
    assert!(b[fade..].iter().all(|v| *v == 1.0), "lands exactly on the dry level");
    chain.set_bypass(0, false);
    let mut c = vec![1.0f32; 1024];
    run_mono(&mut *chain, &mut c);
    assert!(c[0] < 1.01, "starts at the dry level");
    assert!(max_step(&c) < 0.005);
    assert!(c.windows(2).all(|w| w[1] >= w[0]));
    assert!(c[fade..].iter().all(|v| *v == 2.0), "lands exactly on the wet level");
}

#[test]
fn the_bypass_fade_mixes_delay_matched_paths() {
    let mut chain = compile(&spec(vec![item(module("m", "lat32m2"))]), &ctx(1)).unwrap();
    let x = noise(2048, 7);
    let mut out = x.clone();
    run_mono(&mut *chain, &mut out[..1024]);
    chain.set_bypass(0, true);
    run_mono(&mut *chain, &mut out[1024..]);
    // wet is 2 * x[n-32], dry is x[n-32]: any mix of them stays between 1 and 2 times the delayed input
    for n in 1024 + 32..1024 + 600 {
        let d = x[n - 32];
        if d.abs() > 0.1 {
            let ratio = out[n] / d;
            assert!((0.999..=2.001).contains(&ratio), "sample {n}: ratio {ratio}");
        }
    }
    assert_eq!(&out[1024 + 600..], &x[1024 + 600 - 32..2048 - 32]);
}

#[test]
fn a_bypass_toggle_in_the_middle_of_a_fade_stays_continuous() {
    let mut chain = compile(&spec(vec![item(module("m", "times2"))]), &ctx(1)).unwrap();
    let mut out = vec![1.0f32; 1000];
    run_mono(&mut *chain, &mut out[..128]);
    chain.set_bypass(0, true);
    run_mono(&mut *chain, &mut out[128..256]);
    chain.set_bypass(0, false);
    run_mono(&mut *chain, &mut out[256..]);
    assert!(max_step(&out) < 0.005, "step {}", max_step(&out));
}

// ---- stereo modes ----

#[test]
fn each_module_is_one_instance_with_the_chains_channels_and_its_stereo_mode() {
    let (x, y) = (noise(512, 8), noise(512, 9));
    for mode in ALL_STEREO_MODES {
        // 2 channels: one instance in the spec's mode, processing both channels
        clear_probes();
        let mut chain = compile(&spec(vec![item(with_stereo(module("t", "tag"), mode))]), &ctx(2)).unwrap();
        assert_eq!(INSTANCES.with(|i| i.borrow().clone()), vec![(2, mode)], "{mode:?}");
        let (mut l, mut r) = (x.clone(), y.clone());
        run_stereo(&mut *chain, &mut l, &mut r);
        assert_eq!(l, x.iter().map(|v| v * 2.0).collect::<Vec<_>>(), "{mode:?}");
        assert_eq!(r, y.iter().map(|v| v * 2.0).collect::<Vec<_>>(), "{mode:?}");
        // 1 channel: Linked is one 1-channel instance; any other mode is refused, naming the module
        clear_probes();
        let compiled = compile(&spec(vec![item(with_stereo(module("t", "tag"), mode))]), &ctx(1));
        if mode == StereoMode::Linked {
            let mut chain = compiled.unwrap();
            assert_eq!(INSTANCES.with(|i| i.borrow().clone()), vec![(1, StereoMode::Linked)]);
            let mut m = x.clone();
            run_mono(&mut *chain, &mut m);
            assert_eq!(m, x.iter().map(|v| v * 2.0).collect::<Vec<_>>());
        } else {
            match compiled.err() {
                Some(DspError::InvalidSpec(p)) => assert!(p.iter().any(|s| s.contains("module \"t\"")), "{mode:?}: {p:?}"),
                other => panic!("{mode:?}: expected InvalidSpec, got {other:?}"),
            }
            assert!(INSTANCES.with(|i| i.borrow().is_empty()), "{mode:?}: a refused chain creates no instance");
        }
    }
}

#[test]
fn a_builtin_linear_type_refuses_dual_mono_and_mid_side_naming_module_and_mode() {
    for type_id in ["gain", "trim", "cut", "eq"] {
        assert!(compile(&spec(vec![item(module("x", type_id))]), &ctx(2)).is_ok(), "{type_id} linked");
        for (mode, name) in [(StereoMode::DualMono, "dual_mono"), (StereoMode::MidSide, "mid_side")] {
            let err = compile(&spec(vec![item(with_stereo(module("x", type_id), mode))]), &ctx(2)).err();
            let reason = format!("stereo mode {name} is not supported by {type_id}");
            assert_eq!(err, Some(DspError::ModulePrepareFailed { module: "x".to_string(), reason }), "{type_id} {name}");
            // An Off module is not created, so a saved chain can carry it.
            let off = with_activity(with_stereo(module("x", type_id), mode), Activity::Off);
            assert!(compile(&spec(vec![item(off)]), &ctx(2)).is_ok(), "{type_id} {name} off");
        }
    }
}

#[test]
fn type_stereo_modes_lists_a_types_modes() {
    let compiler = GraphCompiler::new(registry());
    assert_eq!(compiler.type_stereo_modes("gain"), Ok(&[StereoMode::Linked][..]));
    assert_eq!(compiler.type_stereo_modes("tag"), Ok(&ALL_STEREO_MODES[..]));
    assert_eq!(compiler.type_stereo_modes("no_such_type"), Err(DspError::UnknownModuleType("no_such_type".to_string())));
}

#[test]
fn meter_returns_the_modules_last_meter_and_none_for_off_or_unrun_modules() {
    let items = vec![
        item(module("a", "metered")),
        item(with_activity(module("o", "metered"), Activity::Off)),
        item(with_activity(module("b", "metered"), Activity::Bypassed)),
        item(module("g", "gain")),
        split("s", vec![lane("x", 0.0, vec![module("l", "metered")]), lane("y", 0.0, vec![])]),
    ];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    assert_eq!(chain.module_count(), 5);
    for index in 0..6 {
        assert_eq!(chain.meter(index), ModuleMeter::NONE, "module {index} before any block");
    }
    let mut audio = noise(MAXB * 3, 41);
    run_mono(&mut *chain, &mut audio);
    let after = |blocks: f32| ModuleMeter { components: 1, gr_max_db: [blocks, 0.0], gr_now_db: [blocks, 0.0], level: 0.5, state: [2, 0], events: 1 };
    assert_eq!(chain.meter(0), after(3.0), "an active module");
    assert_eq!(chain.meter(1), ModuleMeter::NONE, "an Off module");
    assert_eq!(chain.meter(2), after(3.0), "a bypassed module keeps running");
    assert_eq!(chain.meter(3), ModuleMeter::NONE, "a module with no meter");
    assert_eq!(chain.meter(4), after(3.0), "a lane module");
    assert_eq!(chain.meter(5), ModuleMeter::NONE, "out of range");
}

#[test]
fn an_out_of_range_module_param_lane_or_split_index_is_ignored() {
    let items = vec![item(module("g", "gain")), split("s", vec![lane("a", 0.0, vec![]), lane("b", 0.0, vec![])])];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    chain.set_bypass(9, true);
    chain.set_param(9, 0, 1.0);
    chain.set_param(0, 9, 1.0);
    chain.set_lane_mix(9, 0, 0.0);
    chain.set_lane_mix(0, 9, 0.0);
    assert!(chain.param_infos(9).is_empty());
    assert_eq!(chain.module_index("none"), None);
    let x = noise(256, 10);
    let mut a = x.clone();
    run_mono(&mut *chain, &mut a);
    assert_eq!(a, x.iter().map(|v| v + v).collect::<Vec<_>>());
}

// ---- keys ----

fn key_chain(key: Option<KeyRef>, channels: usize, mode: StereoMode) -> Box<dyn CompiledChain> {
    let mut m = with_stereo(module("k", "keyrec"), mode);
    if let Some(k) = key {
        m = with_key(m, k);
    }
    compile(&spec(vec![item(m)]), &ctx(channels)).unwrap()
}

fn run_keys(chain: &mut dyn CompiledChain, keys: &[Option<&[f32]>], frames: usize) -> Vec<Seen> {
    SEEN.with(|s| s.borrow_mut().clear());
    let mut a = vec![0.0f32; frames];
    run(chain, &mut a, None, keys, frames);
    seen()
}

#[test]
fn an_empty_key_list_and_an_own_key_give_the_own_signal() {
    for key in [None, Some(KeyRef::Own)] {
        let mut chain = key_chain(key, 1, StereoMode::Linked);
        let bus = noise(64, 11);
        assert_eq!(run_keys(&mut *chain, &[Some(&bus), Some(&bus)], 64), vec![Seen::Own]);
    }
}

#[test]
fn a_channel_key_gives_that_channels_bus_signal_or_lost() {
    let (a, b) = (noise(64, 12), noise(64, 13));
    let mut chain = key_chain(Some(KeyRef::Channel { channel: 1 }), 1, StereoMode::Linked);
    assert_eq!(run_keys(&mut *chain, &[Some(&a), Some(&b), None, None], 64), vec![Seen::Ext(b.clone())]);
    assert_eq!(run_keys(&mut *chain, &[Some(&a), None, Some(&b), None], 64), vec![Seen::Lost]);
    let mut own = key_chain(Some(KeyRef::Channel { channel: 0 }), 1, StereoMode::Linked);
    assert_eq!(run_keys(&mut *own, &[Some(&a), Some(&b), None, None], 64), vec![Seen::Ext(a)]);
}

#[test]
fn a_group_key_sums_the_present_members_and_is_lost_when_none_are_present() {
    let (a, b, c) = (noise(64, 14), noise(64, 15), noise(64, 16));
    let mut chain = key_chain(Some(KeyRef::Group { group: "g".to_string() }), 1, StereoMode::Linked);
    let sum = |xs: &[&Vec<f32>]| (0..64).map(|i| xs.iter().map(|x| x[i]).fold(0.0, |acc, v| acc + v)).collect::<Vec<f32>>();
    assert_eq!(
        run_keys(&mut *chain, &[None, Some(&a), Some(&b), Some(&c)], 64),
        vec![Seen::Ext(sum(&[&a, &b, &c]))]
    );
    // member 2 is lost: the others still reach the module
    assert_eq!(run_keys(&mut *chain, &[None, Some(&a), None, Some(&c)], 64), vec![Seen::Ext(sum(&[&a, &c]))]);
    assert_eq!(run_keys(&mut *chain, &[Some(&a), None, None, None], 64), vec![Seen::Lost]);
}

#[test]
fn a_dual_mono_or_mid_side_module_gets_the_key_once_per_block() {
    let k = noise(64, 17);
    for mode in [StereoMode::DualMono, StereoMode::MidSide] {
        let mut chain = key_chain(Some(KeyRef::Channel { channel: 2 }), 2, mode);
        SEEN.with(|s| s.borrow_mut().clear());
        let (mut l, mut r) = (vec![0.0f32; 64], vec![0.0f32; 64]);
        run(&mut *chain, &mut l, Some(&mut r), &[None, None, Some(&k), None], 64);
        assert_eq!(seen(), vec![Seen::Ext(k.clone())], "{mode:?}");
        run(&mut *chain, &mut l, Some(&mut r), &[None; 4], 64);
        assert_eq!(&seen()[1..], [Seen::Lost], "{mode:?}");
    }
}

#[test]
fn a_module_inside_a_lane_gets_the_key_too() {
    let k = noise(64, 18);
    let m = with_key(module("k", "keyrec"), KeyRef::Channel { channel: 3 });
    let items = vec![split("s", vec![lane("a", 0.0, vec![]), lane("b", 0.0, vec![m])])];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    assert_eq!(run_keys(&mut *chain, &[None, None, None, Some(&k)], 64), vec![Seen::Ext(k)]);
}

#[test]
fn a_block_longer_than_max_block_is_processed_in_pieces_with_the_right_key_slices() {
    let key = noise(300, 19);
    let x = noise(300, 20);
    let items = vec![item(module("l", "lat32")), item(with_key(module("k", "keyrec"), KeyRef::Channel { channel: 1 }))];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    SEEN.with(|s| s.borrow_mut().clear());
    let mut a = x.clone();
    run(&mut *chain, &mut a, None, &[None, Some(&key)], 300);
    let got: Vec<f32> = seen()
        .into_iter()
        .flat_map(|s| match s {
            Seen::Ext(v) => v,
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    assert_eq!(got, key);
    assert_eq!(seen().len(), 3);
    let mut one_by_one = compile(&spec(vec![item(module("l", "lat32"))]), &ctx(1)).unwrap();
    let mut b = x.clone();
    run(&mut *one_by_one, &mut b, None, &[], 50);
    assert_eq!(a, b);
}

#[test]
fn a_module_that_reads_a_lost_key_as_silence_gets_no_step_when_the_key_goes_away() {
    let items = vec![item(with_key(module("d", "ducker"), KeyRef::Channel { channel: 1 }))];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    let dc = vec![1.0f32; 2048];
    let mut ducked = vec![1.0f32; 2048];
    run(&mut *chain, &mut ducked, None, &[None, Some(&dc)], MAXB);
    assert!(ducked[2047] == 0.5, "the ducker is fully down");
    let mut after = vec![1.0f32; 2048];
    run(&mut *chain, &mut after, None, &[None, None], MAXB);
    assert!((after[0] - ducked[2047]).abs() < 0.001, "no step when the key is lost: {}", after[0]);
    assert!(max_step(&after) <= 0.0006);
    assert!(after.windows(2).all(|w| w[1] >= w[0]));
    assert_eq!(after[2047], 1.0);
}

// ---- lanes ----

#[test]
fn lanes_with_different_latency_sum_with_no_comb_filtering() {
    for channels in [1, 2] {
        let items = vec![split("s", vec![lane("clean", 0.0, vec![]), lane("late", 0.0, vec![module("m", "lat100")])])];
        let mut chain = compile(&spec(items), &ctx(channels)).unwrap();
        assert_eq!(chain.latency_samples(), 100);
        let (x, y) = (noise(1024, 21), noise(1024, 22));
        let (mut l, mut r) = (x.clone(), y.clone());
        run(&mut *chain, &mut l, if channels == 2 { Some(&mut r[..]) } else { None }, &[], 100);
        let expect = |s: &[f32]| (0..1024).map(|n| if n < 100 { 0.0 } else { s[n - 100] * 2.0 }).collect::<Vec<f32>>();
        assert_eq!(l, expect(&x));
        if channels == 2 {
            assert_eq!(r, expect(&y));
        }
    }
}

#[test]
fn three_lanes_align_to_the_longest_and_apply_their_mix() {
    let items = vec![split(
        "s",
        vec![
            lane("a", -6.0, vec![module("a1", "lat40")]),
            lane("b", 0.0, vec![]),
            lane("c", -12.0, vec![module("c1", "lat100")]),
        ],
    )];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    let x = noise(1024, 23);
    let mut out = x.clone();
    run_mono(&mut *chain, &mut out);
    let (ga, gc) = (lin(-6.0), lin(-12.0));
    let expect: Vec<f32> = (0..1024).map(|n| if n < 100 { 0.0 } else { x[n - 100] * (ga + 1.0 + gc) }).collect();
    assert_close(&out, &expect, 1e-5);
}

#[test]
fn split_latency_counts_its_longest_lane_and_adds_to_the_chain() {
    let items = vec![
        item(module("pre", "lat32")),
        split("s", vec![lane("a", 0.0, vec![module("a1", "lat40"), module("a2", "lat40")]), lane("b", 0.0, vec![module("b1", "lat100")])]),
        item(module("post", "lat40")),
    ];
    let chain = compile(&spec(items), &ctx(1)).unwrap();
    assert_eq!(chain.latency_samples(), 32 + 100 + 40);
}

#[test]
fn a_silent_lane_adds_nothing_and_the_spec_mix_applies_with_no_ramp() {
    let items = vec![split("s", vec![lane("a", 0.0, vec![]), lane("b", -90.0, vec![]), lane("c", -200.0, vec![]), lane("d", -6.0, vec![])])];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    let mut out = vec![1.0f32; 64];
    run_mono(&mut *chain, &mut out);
    assert!(out.iter().all(|v| *v == 1.0 + lin(-6.0)), "{}", out[0]);
}

#[test]
fn set_lane_mix_ramps_without_a_step_lands_exactly_and_clamps() {
    let items = vec![split("s", vec![lane("a", 0.0, vec![]), lane("b", 0.0, vec![])])];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    let ramp = (SR as f32 * LANE_MIX_RAMP_MS / 1000.0) as usize;
    let mut warm = vec![1.0f32; 256];
    run_mono(&mut *chain, &mut warm);
    assert!(warm.iter().all(|v| *v == 2.0));
    chain.set_lane_mix(0, 1, -90.0);
    chain.set_lane_mix(0, 0, f32::NAN);
    let mut down = vec![1.0f32; 1500];
    run_mono(&mut *chain, &mut down);
    assert!(down[0] > 1.9);
    assert!(max_step(&down) < 0.02, "step {}", max_step(&down));
    assert!(down[ramp..].iter().all(|v| *v == 1.0));
    chain.set_lane_mix(0, 1, 40.0);
    let mut up = vec![1.0f32; 1500];
    run_mono(&mut *chain, &mut up);
    assert!(max_step(&up) < 0.2);
    assert_eq!(up[1499], 1.0 + lin(12.0));
}

#[test]
fn set_lane_mix_counts_splits_in_order() {
    let items = vec![
        split("s0", vec![lane("a", 0.0, vec![]), lane("b", 0.0, vec![])]),
        split("s1", vec![lane("a", 0.0, vec![]), lane("b", 0.0, vec![])]),
    ];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    chain.set_lane_mix(1, 0, -90.0);
    chain.set_lane_mix(1, 1, -90.0);
    let mut out = vec![1.0f32; 2048];
    run_mono(&mut *chain, &mut out);
    assert_eq!(out[2047], 0.0, "second split is silent, so the chain is silent");
    let mut chain = compile(&spec(vec![split("s0", vec![lane("a", 0.0, vec![]), lane("b", 0.0, vec![])])]), &ctx(1)).unwrap();
    chain.set_lane_mix(0, 0, -90.0);
    let mut out = vec![1.0f32; 2048];
    run_mono(&mut *chain, &mut out);
    assert_eq!(out[2047], 1.0);
}

#[test]
fn module_indexes_count_modules_in_signal_order_lanes_and_off_included() {
    let items = vec![
        item(module("m0", "gain")),
        split(
            "s",
            vec![
                lane("a", 0.0, vec![module("g1", "gain"), with_activity(module("g2", "gain"), Activity::Off)]),
                lane("b", 0.0, vec![module("g3", "gain")]),
            ],
        ),
        item(module("last", "gain")),
    ];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    for (i, id) in ["m0", "g1", "g2", "g3", "last"].iter().enumerate() {
        assert_eq!(chain.module_index(id), Some(i), "{id}");
    }
    assert_eq!(chain.param_infos(1)[0].name, "gain_db");
    assert!(chain.param_infos(2).is_empty());
    // g3 is the only module of lane b: silence it and lane a alone remains
    chain.set_param(3, 0, -90.0);
    let mut out = vec![1.0f32; 2048];
    run_mono(&mut *chain, &mut out);
    assert_eq!(out[2047], 1.0);
}

#[test]
fn a_module_inside_a_lane_can_be_bypassed() {
    let items = vec![split("s", vec![lane("a", 0.0, vec![module("t", "times2")]), lane("b", 0.0, vec![])])];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    chain.set_bypass(0, true);
    let mut out = vec![1.0f32; 2048];
    run_mono(&mut *chain, &mut out);
    assert_eq!(out[2047], 2.0, "bypassed lane module gives the dry signal, so the lanes sum to 1 + 1");
}

// ---- reset, bad input, layout ----

#[test]
fn reset_clears_every_delay_in_the_chain() {
    let items = vec![
        item(module("l", "lat32")),
        item(with_activity(module("b", "lat100"), Activity::Bypassed)),
        split("s", vec![lane("a", 0.0, vec![]), lane("b", 0.0, vec![module("m", "lat40")])]),
    ];
    let mut chain = compile(&spec(items), &ctx(2)).unwrap();
    let (mut l, mut r) = (noise(512, 24), noise(512, 25));
    run_stereo(&mut *chain, &mut l, &mut r);
    chain.reset();
    let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
    run_stereo(&mut *chain, &mut l, &mut r);
    assert!(l.iter().chain(&r).all(|v| *v == 0.0));
}

#[test]
fn non_finite_input_does_not_panic() {
    let items = vec![
        item(with_stereo(module("m", "lat32"), StereoMode::MidSide)),
        item(with_activity(module("b", "lat100"), Activity::Bypassed)),
        split("s", vec![lane("a", 0.0, vec![]), lane("b", 0.0, vec![module("g", "gain")])]),
    ];
    let mut chain = compile(&spec(items), &ctx(2)).unwrap();
    chain.set_bypass(1, false);
    chain.set_param(2, 0, f32::NAN);
    chain.set_param(2, 0, f32::INFINITY);
    chain.set_lane_mix(0, 0, f32::INFINITY);
    let mut l: Vec<f32> = (0..512).map(|i| [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5][i % 4]).collect();
    let mut r = l.clone();
    run_stereo(&mut *chain, &mut l, &mut r);
}

#[test]
fn a_layout_that_does_not_match_the_chain_writes_silence() {
    let mut mono = compile(&spec(vec![]), &ctx(1)).unwrap();
    let (mut l, mut r) = (vec![1.0f32; 64], vec![1.0f32; 64]);
    run_stereo(&mut *mono, &mut l, &mut r);
    assert!(l.iter().chain(&r).all(|v| *v == 0.0));
    let mut stereo = compile(&spec(vec![]), &ctx(2)).unwrap();
    let mut l = vec![1.0f32; 64];
    run_mono(&mut *stereo, &mut l);
    assert!(l.iter().all(|v| *v == 0.0));
}

// ---- non-finite audio, overflow, latency caps, counters ----

#[test]
fn a_stateful_module_that_goes_non_finite_is_reset_and_its_output_recovers() {
    clear_probes();
    let mut mono = compile(&spec(vec![item(module("p", "polenan"))]), &ctx(1)).unwrap();
    let mut first = vec![0.5f32; MAXB];
    run_mono(&mut *mono, &mut first);
    assert!(first.iter().all(|v| *v == 0.5), "the poisoned block is the dry input");
    assert_eq!(mono.take_non_finite(), MAXB as u64);
    assert_eq!(mono.take_non_finite(), 0, "reading resets the count");
    let mut later = vec![0.5f32; MAXB * 4];
    run_mono(&mut *mono, &mut later);
    assert!((later[MAXB * 4 - 1] - 0.5).abs() < 1e-6, "recovered to {}", later[MAXB * 4 - 1]);
    assert_eq!(mono.take_non_finite(), 0);

    let items = vec![item(with_stereo(module("p", "polenan"), StereoMode::MidSide))];
    let mut stereo = compile(&spec(items), &ctx(2)).unwrap();
    let (mut l, mut r) = (vec![0.5f32; MAXB], vec![0.5f32; MAXB]);
    run_stereo(&mut *stereo, &mut l, &mut r);
    assert!(l.iter().chain(&r).all(|v| *v == 0.5), "the poisoned block is the dry input");
    assert_eq!(stereo.take_non_finite(), MAXB as u64, "the one instance poisons only the left channel");
    let (mut l, mut r) = (vec![0.5f32; MAXB * 4], vec![0.25f32; MAXB * 4]);
    run_stereo(&mut *stereo, &mut l, &mut r);
    assert!((l[MAXB * 4 - 1] - 0.5).abs() < 1e-6 && (r[MAXB * 4 - 1] - 0.25).abs() < 1e-6);
}

#[test]
fn one_non_finite_sample_never_reaches_the_next_module() {
    clear_probes();
    let items = vec![item(module("n", "nanonce")), item(module("p", "pole"))];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    let mut audio = vec![0.5f32; MAXB * 8];
    run_mono(&mut *chain, &mut audio);
    assert!(audio.iter().all(|v| v.is_finite()));
    assert!((audio[MAXB * 8 - 1] - 0.5).abs() < 1e-6);
    assert_eq!(chain.take_non_finite(), 1);
}

#[test]
fn a_muted_lane_holding_infinity_does_not_affect_a_clean_lane() {
    for channels in [1, 2] {
        let items = vec![split("s", vec![lane("clean", 0.0, vec![]), lane("muted", -90.0, vec![module("b", "blowup")])])];
        let mut chain = compile(&spec(items), &ctx(channels)).unwrap();
        let (mut l, mut r) = (vec![0.5f32; MAXB * 4], vec![-0.25f32; MAXB * 4]);
        if channels == 2 {
            run_stereo(&mut *chain, &mut l, &mut r);
            assert!(r.iter().all(|v| *v == -0.25));
        } else {
            run_mono(&mut *chain, &mut l);
        }
        assert!(l.iter().all(|v| *v == 0.5), "channels {channels}");
        assert!(chain.take_non_finite() > 0);
    }
    let items = vec![split("s", vec![lane("clean", 0.0, vec![]), lane("loud", 0.0, vec![module("b", "blowup")])])];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    let mut l = vec![0.5f32; MAXB];
    run_mono(&mut *chain, &mut l);
    assert!(l.iter().all(|v| *v == 1.0), "an unmuted lane that blows up passes its dry input");
}

#[test]
fn a_stereo_signal_near_the_f32_limit_gives_a_finite_group_key() {
    clear_probes();
    let items = vec![item(with_key(module("k", "keyrec"), KeyRef::Group { group: "g".to_string() }))];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    let big = vec![3e38f32; 8];
    let nan = vec![f32::NAN; 8];
    let mut audio = vec![0.0f32; 8];
    run(&mut *chain, &mut audio, None, &[None, Some(&big), Some(&big), Some(&big)], MAXB);
    run(&mut *chain, &mut audio, None, &[None, Some(&big), Some(&nan), None], MAXB);
    assert_eq!(seen(), vec![Seen::Ext(vec![1e6; 8]), Seen::Ext(vec![1e6; 8])]);
}

#[test]
fn a_module_or_chain_over_the_latency_caps_is_refused() {
    let one = |t: &str| item(module("m", t));
    assert!(compile(&spec(vec![one("lat96000")]), &ctx(2)).is_ok(), "exactly the module cap is allowed");
    assert_eq!(MAX_MODULE_LATENCY, 96_000);
    assert!(matches!(compile(&spec(vec![one("lat96001")]), &ctx(2)), Err(DspError::BadValue { .. })));
    let two = vec![item(module("a", "lat96000")), item(module("b", "lat96000"))];
    assert_eq!(compile(&spec(two.clone()), &ctx(1)).unwrap().latency_samples(), MAX_CHAIN_LATENCY);
    let mut over = two;
    over.push(item(module("c", "lat32")));
    assert!(matches!(compile(&spec(over), &ctx(1)), Err(DspError::BadValue { .. })));
    let lane_over = vec![split("s", vec![lane("a", 0.0, vec![module("a", "lat96000"), module("b", "lat96000"), module("c", "lat32")]), lane("b", 0.0, vec![])])];
    assert!(matches!(compile(&spec(lane_over), &ctx(1)), Err(DspError::BadValue { .. })));
    let split_adds = vec![
        item(module("m", "lat96000")),
        split("s", vec![lane("a", 0.0, vec![module("a", "lat96000"), module("b", "lat96000")]), lane("b", 0.0, vec![])]),
    ];
    assert!(matches!(compile(&spec(split_adds), &ctx(1)), Err(DspError::BadValue { .. })));
    let off = with_activity(module("o", "lat96001"), Activity::Off);
    assert!(compile(&spec(vec![item(off)]), &ctx(1)).is_ok(), "an Off module is never created");
}

#[test]
fn module_count_counts_every_module_with_off_and_lane_modules() {
    let items = vec![
        item(module("a", "gain")),
        item(with_activity(module("b", "gain"), Activity::Off)),
        split("s", vec![lane("x", 0.0, vec![module("c", "gain"), module("d", "gain")]), lane("y", 0.0, vec![])]),
    ];
    assert_eq!(compile(&spec(items), &ctx(1)).unwrap().module_count(), 4);
    assert_eq!(compile(&spec(vec![]), &ctx(1)).unwrap().module_count(), 0);
}

#[test]
fn a_lane_mix_ramp_is_the_same_smooth_monotone_ramp_at_any_block_size() {
    for block in [1usize, 7, 16, 100, MAXB] {
        let items = vec![split("s", vec![lane("a", 0.0, vec![]), lane("b", -90.0, vec![])])];
        let mut chain = compile(&spec(items), &ctx(1)).unwrap();
        chain.set_lane_mix(0, 0, -20.0);
        let mut audio = vec![1.0f32; 2000];
        run(&mut *chain, &mut audio, None, &[], block);
        assert!(audio.windows(2).all(|w| w[1] <= w[0]), "block {block}: monotone");
        assert!(max_step(&audio) < 0.03, "block {block}: step {}", max_step(&audio));
        assert_eq!(audio[1999], lin(-20.0), "block {block}: lands exactly");
    }
}

// ---- no allocation ----

#[test]
fn process_set_bypass_set_param_set_lane_mix_and_reset_never_allocate_or_free() {
    let items = vec![
        item(module("g", "gain")),
        item(with_stereo(module("l", "lat32m2"), StereoMode::DualMono)),
        item(with_stereo(module("t", "tag"), StereoMode::MidSide)),
        item(with_key(module("d1", "ducker"), KeyRef::Group { group: "g".to_string() })),
        item(with_key(module("d2", "ducker"), KeyRef::Channel { channel: 1 })),
        split("s", vec![lane("a", 0.0, vec![module("a1", "lat40")]), lane("b", -3.0, vec![module("b1", "gain")])]),
    ];
    let mut chain = compile(&spec(items), &ctx(2)).unwrap();
    let blocks = 60;
    let frames = 128;
    let key_a = noise(frames * 3, 26);
    let key_b = noise(frames * 3, 27);
    let mut left = noise(frames * 3, 28);
    let mut right = noise(frames * 3, 29);

    // the counter itself works
    let before = ALLOCS.with(|c| c.get());
    let probe = vec![0u8; 16];
    assert!(ALLOCS.with(|c| c.get()) > before);
    drop(probe);

    let allocs = ALLOCS.with(|c| c.get());
    let frees = FREES.with(|c| c.get());
    for block in 0..blocks {
        let len = if block == 30 { frames * 3 } else { frames };
        let bus: [Option<&[f32]>; 4] = [Some(&key_a[..len]), if block % 7 == 0 { None } else { Some(&key_b[..len]) }, None, Some(&key_a[..len])];
        let mut io = ChainIo {
            left: &mut left[..len],
            right: Some(&mut right[..len]),
            keys: KeyBus { channels: &bus },
        };
        chain.process(&mut io);
        chain.set_bypass(block % 6, block % 2 == 0);
        chain.set_param(0, 0, -(block as f32));
        chain.set_param(7, 0, block as f32);
        chain.set_lane_mix(0, block % 2, -(block as f32));
        if block == 40 {
            chain.reset();
        }
    }
    assert_eq!(ALLOCS.with(|c| c.get()), allocs, "allocations on the audio path");
    assert_eq!(FREES.with(|c| c.get()), frees, "frees on the audio path");
}

// ---- whole-module dry recovery, sanitized split sums, block-invariant ramps ----

#[test]
fn when_one_channel_of_a_stereo_aware_module_fails_both_sides_are_the_dry_input_and_the_instance_is_reset() {
    for mode in [StereoMode::MidSide, StereoMode::DualMono] {
        clear_probes();
        let items = vec![item(with_stereo(module("b", "blowright"), mode))];
        let mut chain = compile(&spec(items), &ctx(2)).unwrap();
        let (mut l, mut r) = (vec![0.6f32; 8], vec![0.4f32; 8]);
        run_stereo(&mut *chain, &mut l, &mut r);
        assert_eq!(l, vec![0.6f32; 8], "{mode:?}: the healthy channel is the dry input too");
        assert_eq!(r, vec![0.4f32; 8], "{mode:?}: the failed channel is the dry input");
        assert_eq!(RESETS.with(|c| c.get()), 1, "{mode:?}: the one instance is reset");
        assert_eq!(chain.take_non_finite(), 8, "{mode:?}");
    }
}

#[test]
fn a_failed_module_outputs_the_delay_matched_dry_input() {
    clear_probes();
    let mut chain = compile(&spec(vec![item(module("n", "lat32nan"))]), &ctx(1)).unwrap();
    let x = noise(MAXB, 40);
    let mut a = x.clone();
    run_mono(&mut *chain, &mut a);
    assert_eq!(a[..32], vec![0.0f32; 32][..], "the dry copy is delayed by the module latency");
    assert_eq!(a[32..], x[..MAXB - 32]);
    assert_eq!(chain.take_non_finite(), 1);
}

#[test]
fn a_failed_stateful_module_recovers_and_never_poisons_the_next_module() {
    clear_probes();
    let items = vec![item(module("p", "polenan")), item(module("i", "inrec"))];
    let mut chain = compile(&spec(items), &ctx(1)).unwrap();
    let mut audio = vec![0.5f32; MAXB * 4];
    run_mono(&mut *chain, &mut audio);
    let seen_inputs = INPUTS.with(|v| v.borrow().clone());
    assert!(seen_inputs.iter().all(|v| v.is_finite()), "{seen_inputs:?}");
    assert!((seen_inputs[3] - 0.5).abs() < 1e-6, "recovered to {}", seen_inputs[3]);
    assert!(audio.iter().all(|v| v.is_finite()));
    assert!((audio[MAXB * 4 - 1] - 0.5).abs() < 1e-6);
}

#[test]
fn a_finite_signal_near_the_f32_limit_through_two_0_db_lanes_gives_a_finite_input_to_the_next_module() {
    clear_probes();
    let items = vec![
        split("s", vec![lane("a", 0.0, vec![]), lane("b", 0.0, vec![])]),
        item(module("i", "inrec")),
    ];
    for channels in [1, 2] {
        let mut chain = compile(&spec(items.clone()), &ctx(channels)).unwrap();
        let (mut l, mut r) = (vec![3e38f32; 8], vec![-3e38f32; 8]);
        run(&mut *chain, &mut l, if channels == 2 { Some(&mut r[..]) } else { None }, &[], MAXB);
        assert!(INPUTS.with(|v| v.borrow().iter().all(|s| s.is_finite())), "channels {channels}");
        assert!(l.iter().all(|v| v.is_finite()));
        assert!(r.iter().all(|v| v.is_finite()));
        assert_eq!(chain.take_non_finite(), if channels == 2 { 16 } else { 8 }, "channels {channels}");
    }
}

/// Samples where the slope changes: a ramp that converts dB to gain once per segment bends only there.
fn bends(audio: &[f32]) -> usize {
    audio.windows(3).filter(|w| (w[2] - 2.0 * w[1] + w[0]).abs() > 1e-6).count()
}

#[test]
fn a_960_sample_lane_ramp_bends_at_most_once_per_16_samples_and_is_the_same_at_any_block_size() {
    let items = vec![split("s", vec![lane("a", 0.0, vec![]), lane("b", -90.0, vec![])])];
    let mut reference: Option<Vec<f32>> = None;
    for block in [1usize, 7, 17, 64] {
        let mut chain = compile(&spec(items.clone()), &ctx(1)).unwrap();
        chain.set_lane_mix(0, 0, -40.0);
        let mut audio = vec![1.0f32; 960];
        run(&mut *chain, &mut audio, None, &[], block);
        assert!(bends(&audio) >= 10 && bends(&audio) <= 60, "block {block}: {} bends", bends(&audio));
        assert!(max_step(&audio) < 0.03, "block {block}: step {}", max_step(&audio));
        assert_eq!(audio[959], lin(-40.0), "block {block}: lands exactly");
        match &reference {
            None => reference = Some(audio),
            Some(first) => assert_eq!(&audio, first, "block {block} differs from block 1"),
        }
    }
}

#[test]
fn a_960_sample_bypass_fade_bends_at_most_once_per_16_samples_and_is_the_same_at_any_block_size() {
    let mut reference: Option<Vec<f32>> = None;
    for block in [1usize, 7, 17, 64] {
        let mut chain = compile(&spec(vec![item(module("t", "times2"))]), &ctx(1)).unwrap();
        chain.set_bypass(0, true);
        let mut audio = vec![1.0f32; 960];
        run(&mut *chain, &mut audio, None, &[], block);
        assert!(bends(&audio) >= 10 && bends(&audio) <= 60, "block {block}: {} bends", bends(&audio));
        assert!(max_step(&audio) < 0.01, "block {block}: step {}", max_step(&audio));
        assert_eq!(audio[959], 1.0, "block {block}: lands on the dry signal");
        match &reference {
            None => reference = Some(audio),
            Some(first) => assert_eq!(&audio, first, "block {block} differs from block 1"),
        }
    }
}

#[test]
fn split_lane_counts_lists_the_lanes_of_every_split_in_order() {
    assert!(compile(&spec(vec![item(module("g", "gain"))]), &ctx(1)).unwrap().split_lane_counts().is_empty());
    let items = vec![
        split("s1", vec![lane("a", 0.0, vec![module("m", "gain")]), lane("b", 0.0, vec![]), lane("c", 0.0, vec![])]),
        item(module("g", "gain")),
        split("s2", vec![lane("a", 0.0, vec![]), lane("b", 0.0, vec![])]),
    ];
    assert_eq!(compile(&spec(items), &ctx(2)).unwrap().split_lane_counts(), vec![3, 2]);
}

#[test]
fn a_latent_module_stays_on_dry_after_recovery_and_never_drops_out() {
    clear_probes();
    let mut chain = compile(&spec(vec![item(module("n", "lat32nan"))]), &ctx(1)).unwrap();
    let mut audio = vec![0.5f32; MAXB * 8];
    run_mono(&mut *chain, &mut audio);
    assert_eq!(chain.take_non_finite(), 1);
    let holes = audio[32..].iter().filter(|v| (**v - 0.5).abs() > 1e-6).count();
    assert_eq!(holes, 0, "the output left the delayed dry signal during recovery");
}

// ---- module version, flavors and discrete params ----

thread_local! {
    static STEP_SEEN: Cell<f32> = const { Cell::new(f32::NAN) };
}

static STEPPED_PARAMS: [ParamInfo; 1] = [ParamInfo { name: "slope", min: 0.0, max: 12.0, default: 0.0 }];

struct Stepped;

impl Module for Stepped {
    fn prepare(&mut self, _config: &ProcessConfig) -> Result<(), DspError> {
        Ok(())
    }
    fn latency_samples(&self) -> u32 {
        0
    }
    fn reset(&mut self) {}
    fn params(&self) -> &'static [ParamInfo] {
        &STEPPED_PARAMS
    }
    fn set_param(&mut self, _index: usize, value: f32) {
        STEP_SEEN.with(|s| s.set(value));
    }
    fn param(&self, _index: usize) -> f32 {
        0.0
    }
    fn process(&mut self, _io: &mut BlockIo<'_>) {}
    fn save_state(&self) -> ParamMap {
        ParamMap::new()
    }
    fn load_state(&mut self, _state: &ParamMap) -> Result<(), DspError> {
        Ok(())
    }
    fn flavors(&self) -> &'static [&'static str] {
        &["clean"]
    }
    fn param_steps(&self, _index: usize) -> &'static [f32] {
        &[0.0, 6.0, 12.0]
    }
}

fn compile_stepped(m: ModuleSpec) -> Result<Box<dyn CompiledChain>, DspError> {
    let mut r = registry();
    r.register("stepped", || Box::new(Stepped));
    GraphCompiler::new(r).compile(&spec(vec![item(m)]), &ctx(1))
}

#[test]
fn compile_refuses_an_unknown_flavor_or_another_type_version_naming_the_module() {
    let refused = |result: Result<Box<dyn CompiledChain>, DspError>| {
        matches!(result, Err(DspError::ModulePrepareFailed { module, .. }) if module == "x")
    };
    let mut flavored = module("x", "stepped");
    flavored.flavor = Some("vintage".into());
    assert!(refused(compile_stepped(flavored.clone())));
    let mut versioned = module("x", "stepped");
    versioned.type_version = 2;
    assert!(refused(compile_stepped(versioned)));
    assert!(compile_stepped(with_activity(flavored.clone(), Activity::Off)).is_ok(), "an Off module is not created");
    flavored.flavor = Some("clean".into());
    assert!(compile_stepped(flavored).is_ok());
    assert!(compile_stepped(module("x", "stepped")).is_ok());
}

#[test]
fn a_discrete_param_is_sent_as_the_nearest_step_and_a_tie_goes_up() {
    let mut chain = compile_stepped(module("x", "stepped")).unwrap();
    for (value, sent) in [(2.9, 0.0), (3.0, 6.0), (8.9, 6.0), (9.0, 12.0), (12.0, 12.0)] {
        chain.set_param(0, 0, value);
        assert_eq!(STEP_SEEN.with(Cell::get), sent, "value {value}");
    }
}
