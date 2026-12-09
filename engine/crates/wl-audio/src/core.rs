//! The audio side: everything the device callback runs, once per engine block of 128 frames.
//!
//! Real-time rules (CORE-API 1, lib.rs): no allocation, freeing, locks, I/O or logging here. Messages come through a
//! lock-free ring and apply at block boundaries; replaced objects go back through the trash ring.
//!
//! Signal flow per block: transport plan -> song pages -> its stems, each into its target with its gain, pan and ramp
//! (group ears, group house, click + count-in, guide) -> group house levels and mutes; device inputs -> input strips;
//! strips -> shared fx sends -> reverb / delay returns; per musician: sends -> tone EQ -> master x safety envelope ->
//! limiter -> phone packet and monitor outputs; group house -> house delay -> house outputs; solo bus -> listen limiter
//! -> listen outputs.
use crate::backend::AudioIo;
use crate::clock::server_time_us;
use crate::consts::*;
use crate::cue::Cue;
use crate::msg::*;
use crate::pad::Pad;
use crate::stems::{PagePool, PLAYHEADS, READ_AHEAD};
use wl_dsp::chain::{ChainIo, CompiledChain, KeyBus};
use wl_dsp::module::{BlockIo, KeyInput, Module};
use rtrb::{Consumer, Producer};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use wl_core::packet::{f32_to_s16, FLAG_DISCONTINUITY, FLAG_FADE, FLAG_SILENCE};
use wl_core::safety::{Envelope, EnvelopeTrigger};
use wl_core::transport::{Catalog, ClickHit, SongKey, StemRun, TransportMachine, MAX_RUNS};
use wl_core::types::Safety;

#[derive(Clone)]
pub(crate) struct Stereo {
    pub l: [f32; BLOCK],
    pub r: [f32; BLOCK],
}

impl Stereo {
    pub(crate) const ZERO: Stereo = Stereo { l: [0.0; BLOCK], r: [0.0; BLOCK] };

    fn clear(&mut self) {
        self.l.fill(0.0);
        self.r.fill(0.0);
    }
}

/// One musician's mix and its two listener paths (CORE-API 7, 8): the phone stream and the monitor outputs, each with
/// its own safety envelope and limiter, so a ramp on one path never moves the other.
pub(crate) struct Bus {
    pub epoch: u32,
    pub gains: MixGains,
    pub cur: [[f32; 2]; MAX_SOURCES],
    pub master: f32,
    /// The phone stream's envelope.
    pub env: Envelope,
    pub safety: Safety,
    /// The phone joined at least once: device restarts and unfade bring it back through safe start.
    pub joined: bool,
    pub eq: Box<dyn Module>,
    pub tilt_index: usize,
    /// The phone stream's limiter and its output (the packets).
    pub lim: Box<dyn Module>,
    pub out: Stereo,
    /// The monitor path: envelope, patched at least once, limiter, output.
    pub mon_env: Envelope,
    pub mon_joined: bool,
    pub mon_lim: Box<dyn Module>,
    pub mon_out: Stereo,
    /// The mix was on an output in the last block (the monitor path runs only then).
    pub monitored: bool,
    pub env_buf: [f32; BLOCK],
    pub peak: [f32; 2],
    pub gr_db: f32,
}

impl Bus {
    pub(crate) fn new(
        epoch: u32,
        gains: MixGains,
        safety: Safety,
        ears_faded: bool,
        eq: (Box<dyn Module>, usize),
        lims: [Box<dyn Module>; 2],
    ) -> Box<Bus> {
        let [lim, mon_lim] = lims;
        Box::new(Bus {
            epoch,
            gains,
            cur: [[0.0; 2]; MAX_SOURCES],
            master: gains.master,
            env: Envelope::new(safety, ears_faded),
            safety,
            joined: false,
            eq: eq.0,
            tilt_index: eq.1,
            lim,
            out: Stereo::ZERO,
            mon_env: Envelope::new(safety, ears_faded),
            mon_joined: false,
            mon_lim,
            mon_out: Stereo::ZERO,
            monitored: false,
            env_buf: [0.0; BLOCK],
            peak: [0.0; 2],
            gr_db: 0.0,
        })
    }

    fn ceiling(&self) -> f32 {
        let c = self.gains.ceiling_db.min(self.safety.ceiling_db);
        if c.is_finite() { c.clamp(-12.0, 0.0) } else { -12.0 }
    }

    /// Both limiters take the ceiling in force (CORE-API section 8).
    fn set_ceiling(&mut self) {
        let c = self.ceiling();
        self.lim.set_param(0, c);
        self.mon_lim.set_param(0, c);
    }
}

/// Every source buffer of the current block.
pub(crate) struct Sources {
    inp: Box<[[f32; BLOCK]]>,
    /// The ears of every group: every stem of the group, before its house level and mute (a mix, a monitor output, a
    /// solo and a phone's meters).
    grp: Box<[Stereo]>,
    /// The house of every group: only the stems with `house: true`, after the group's house level and mute (the house
    /// delay, `grp:*` on a house output, the `house` sum and the engineer's `groups` meters).
    grp_house: Box<[Stereo]>,
    click: Stereo,
    guide: Stereo,
    /// The soloed stem of the playing song, before its level (CORE-API 11, 2026-11-30).
    stem: Stereo,
    fx: [Stereo; 2],
    /// The sum of every group's house buffer.
    house: Stereo,
    stereo: [bool; MAX_SOURCES],
}

impl Sources {
    /// (left, right, stereo); a mono source gives its one buffer twice. A group is its ears (CORE-API 4).
    fn get(&self, idx: usize) -> (&[f32; BLOCK], &[f32; BLOCK], bool) {
        if idx < MAX_IN {
            let l = &self.inp[idx];
            if self.stereo[idx] && idx + 1 < MAX_IN { (l, &self.inp[idx + 1], true) } else { (l, l, false) }
        } else if idx < SRC_CLICK {
            let g = &self.grp[idx - SRC_GROUP0];
            (&g.l, &g.r, true)
        } else if idx == SRC_CLICK {
            (&self.click.l, &self.click.r, true)
        } else if idx == SRC_GUIDE {
            (&self.guide.l, &self.guide.r, true)
        } else if idx == SRC_HOUSE {
            (&self.house.l, &self.house.r, true)
        } else if idx == SRC_STEM {
            (&self.stem.l, &self.stem.r, true)
        } else {
            let f = &self.fx[(idx - SRC_FX0).min(1)];
            (&f.l, &f.r, true)
        }
    }
}

fn accumulate(out: &mut Stereo, l: &[f32; BLOCK], r: &[f32; BLOCK], from: [f32; 2], to: [f32; 2]) {
    if from == to {
        let [gl, gr] = to;
        for i in 0..BLOCK {
            out.l[i] += l[i] * gl;
            out.r[i] += r[i] * gr;
        }
    } else {
        let dl = (to[0] - from[0]) / BLOCK as f32;
        let dr = (to[1] - from[1]) / BLOCK as f32;
        for i in 0..BLOCK {
            let k = (i + 1) as f32;
            out.l[i] += l[i] * (from[0] + dl * k);
            out.r[i] += r[i] * (from[1] + dr * k);
        }
    }
}

/// The synthesised count-in click (SONG-PACKAGE 4): a short decaying sine, higher on the first beat of a bar.
struct ClickSynth {
    phase: f32,
    step: f32,
    left: u32,
}

const CLICK_FRAMES: u32 = 1200;
const CLICK_LEVEL: f32 = 0.5;

impl ClickSynth {
    fn render(&mut self, hits: &[ClickHit], out: &mut Stereo) {
        let mut h = 0;
        for i in 0..BLOCK {
            while h < hits.len() && hits[h].frame as usize <= i {
                self.left = CLICK_FRAMES;
                self.phase = 0.0;
                self.step = if hits[h].accent { 1500.0 } else { 1000.0 } / RATE as f32;
                h += 1;
            }
            if self.left > 0 {
                let env = self.left as f32 / CLICK_FRAMES as f32;
                let s = (self.phase * std::f32::consts::TAU).sin() * CLICK_LEVEL * env * env;
                out.l[i] += s;
                out.r[i] += s;
                self.phase = (self.phase + self.step).fract();
                self.left -= 1;
            }
        }
    }
}

/// House delay (ROUTING 3): every group on a house output, delayed by whole samples; a change crossfades the old
/// and the new tap over 20 ms. A change during that crossfade waits for its end and then crossfades on from there
/// (a slider drag sends several within 20 ms; dropping the partial blend would click: review 13, finding 5).
pub(crate) struct HouseDelay {
    buf: Box<[f32]>,
    pos: usize,
    cur: usize,
    old: usize,
    fade_left: usize,
    /// The latest change that arrived during a crossfade.
    next: Option<usize>,
    out: Box<[Stereo]>,
    /// The sum of every delayed group (the `house` source on a house output).
    sum: Stereo,
}

const DELAY_LEN: usize = 8192;
const DELAY_FADE: usize = 960;

impl HouseDelay {
    fn new(samples: u32) -> Self {
        let d = (samples as usize).min(DELAY_LEN - 1);
        HouseDelay {
            buf: vec![0.0; DELAY_LEN * 2 * MAX_GROUPS].into_boxed_slice(),
            pos: 0,
            cur: d,
            old: d,
            fade_left: 0,
            next: None,
            out: vec![Stereo::ZERO; MAX_GROUPS].into_boxed_slice(),
            sum: Stereo::ZERO,
        }
    }

    fn set(&mut self, samples: u32) {
        let d = (samples as usize).min(DELAY_LEN - 1);
        if self.fade_left > 0 {
            self.next = (d != self.cur).then_some(d);
        } else {
            self.fade_to(d);
        }
    }

    fn fade_to(&mut self, d: usize) {
        if d != self.cur {
            self.old = self.cur;
            self.cur = d;
            self.fade_left = DELAY_FADE;
        }
    }

    fn process(&mut self, grp: &[Stereo]) {
        let mask = DELAY_LEN - 1;
        for (g, input) in grp.iter().enumerate().take(MAX_GROUPS) {
            let out = &mut self.out[g];
            for c in 0..2 {
                let line = &mut self.buf[(2 * g + c) * DELAY_LEN..(2 * g + c + 1) * DELAY_LEN];
                let (src, dst) = if c == 0 { (&input.l, &mut out.l) } else { (&input.r, &mut out.r) };
                let mut pos = self.pos;
                let mut fade = self.fade_left;
                for i in 0..BLOCK {
                    line[pos] = src[i];
                    let new = line[(pos + DELAY_LEN - self.cur) & mask];
                    dst[i] = if fade > 0 {
                        let w = (DELAY_FADE - fade + 1) as f32 / DELAY_FADE as f32;
                        let old = line[(pos + DELAY_LEN - self.old) & mask];
                        old * (1.0 - w) + new * w
                    } else {
                        new
                    };
                    pos = (pos + 1) & mask;
                    fade = fade.saturating_sub(1);
                }
            }
        }
        self.sum.clear();
        for g in self.out.iter() {
            for i in 0..BLOCK {
                self.sum.l[i] += g.l[i];
                self.sum.r[i] += g.r[i];
            }
        }
        self.pos = (self.pos + BLOCK) & mask;
        self.fade_left = self.fade_left.saturating_sub(BLOCK);
        if self.fade_left == 0 {
            if let Some(d) = self.next.take() {
                self.fade_to(d);
            }
        }
    }
}

pub(crate) struct CoreQueues {
    pub rx: Consumer<ToAudio>,
    pub reports: Producer<Report>,
    /// One slot: the machine's whole state after a report was lost (`Snapshot`, CORE-API 11, 2026-11-30).
    pub snapshot: Producer<Snapshot>,
    pub trash: Producer<Trash>,
    pub packets: Producer<PacketFrame>,
    pub meters: Producer<MeterFrame>,
}

pub(crate) struct Core {
    pub(crate) clock: u64,
    q: CoreQueues,
    shared: Arc<Shared>,
    pool: Arc<PagePool>,
    in_fifo: Box<[f32]>,
    in_frames: usize,
    out_fifo: Box<[f32]>,
    out_frames: usize,
    primed: bool,
    packets_on: bool,
    machine: TransportMachine,
    /// The catalogs this core has applied, what the last one left as it was (`keep_begun`), the last command it applied, and
    /// the reports the ring could not take, each one with the count the last snapshot carried (CORE-API 11, 2026-11-30).
    catalogs: u64,
    kept: Kept,
    applied_seq: u64,
    drops: u64,
    snapshot_drops: u64,
    catalog: Arc<Catalog>,
    songs: Box<SongTable>,
    song_buf: Box<[f32]>,
    page_hint: usize,
    click: ClickSynth,
    disc: bool,
    /// The pad's voices, into the `pads` group's ears and house buffer (CORE-API 11, 2026-11-30).
    pad: Box<Pad>,
    /// The spoken cues: the guide's duck and the pack's words in the guide bus (CORE-API 11, 2026-11-30 player phase 5).
    cue: Box<Cue>,
    src: Sources,
    /// Each group's house level as a gain and its house mute, and the gain the house buffer ramps to (`group_levels`).
    grp_level: [f32; MAX_GROUPS],
    grp_mute: [bool; MAX_GROUPS],
    grp_gain: [[f32; 2]; MAX_GROUPS],
    strips: Vec<Option<Box<dyn CompiledChain>>>,
    in_used: [bool; MAX_IN],
    fx: [Option<Box<dyn Module>>; 2],
    fx_send: Box<[[[f32; 2]; 2]]>,
    fx_idle: [u32; 2],
    buses: Vec<Option<Box<Bus>>>,
    ears_faded: bool,
    solos: Box<SoloTable>,
    solo_bus: Stereo,
    listen: Box<dyn Module>,
    house: HouseDelay,
    routes: Box<RoutingTable>,
    out: Box<[[f32; BLOCK]]>,
    meter_in: [f32; MAX_IN],
    meter_grp: [f32; MAX_GROUPS],
    meter_grp_src: [f32; MAX_GROUPS],
    /// The stems of the run that plays (the plan's first), after their levels (CORE-API 11, 2026-11-30).
    stem_meter: StemMeter,
    meter_out: [f32; MAX_OUT],
    meter_misc: [f32; 5],
    meter_blocks: u32,
    fade_out: Option<u32>,
    fade_gain: [f32; BLOCK],
    /// One output's own fade-in gains for this block (`OutRoute::ramp`).
    ramp_buf: [f32; BLOCK],
    pcm: [i16; 2 * BLOCK],
}

impl Core {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        q: CoreQueues,
        shared: Arc<Shared>,
        pool: Arc<PagePool>,
        catalog: Arc<Catalog>,
        songs: Box<SongTable>,
        listen: Box<dyn Module>,
        house_delay: u32,
        ears_faded: bool,
    ) -> Box<Core> {
        Box::new(Core {
            clock: 0,
            q,
            shared,
            pool,
            in_fifo: vec![0.0; (CHUNK + BLOCK) * MAX_IN].into_boxed_slice(),
            in_frames: 0,
            out_fifo: vec![0.0; (CHUNK + 4 * BLOCK) * MAX_OUT].into_boxed_slice(),
            out_frames: 0,
            primed: false,
            packets_on: true,
            machine: TransportMachine::new(catalog.clone(), BLOCK as u32),
            catalogs: 0,
            kept: Kept::new(),
            applied_seq: 0,
            drops: 0,
            snapshot_drops: 0,
            catalog,
            songs,
            song_buf: vec![0.0; BLOCK * crate::stems::MAX_WIDTH].into_boxed_slice(),
            page_hint: 0,
            click: ClickSynth { phase: 0.0, step: 0.0, left: 0 },
            disc: false,
            pad: Pad::new(),
            cue: Cue::new(),
            src: Sources {
                inp: vec![[0.0; BLOCK]; MAX_IN].into_boxed_slice(),
                grp: vec![Stereo::ZERO; MAX_GROUPS].into_boxed_slice(),
                grp_house: vec![Stereo::ZERO; MAX_GROUPS].into_boxed_slice(),
                click: Stereo::ZERO,
                guide: Stereo::ZERO,
                stem: Stereo::ZERO,
                fx: [Stereo::ZERO, Stereo::ZERO],
                house: Stereo::ZERO,
                stereo: [false; MAX_SOURCES],
            },
            grp_level: [1.0; MAX_GROUPS],
            grp_mute: [false; MAX_GROUPS],
            grp_gain: [[1.0; 2]; MAX_GROUPS],
            strips: (0..MAX_IN).map(|_| None).collect(),
            in_used: [false; MAX_IN],
            fx: [None, None],
            fx_send: vec![[[0.0; 2]; 2]; MAX_IN].into_boxed_slice(),
            fx_idle: [FX_IDLE_BLOCKS; 2],
            buses: (0..MAX_MUSICIANS).map(|_| None).collect(),
            ears_faded,
            solos: Box::new(SoloTable::new()),
            solo_bus: Stereo::ZERO,
            listen,
            house: HouseDelay::new(house_delay),
            routes: Box::new(RoutingTable { routes: Vec::new(), stereo: [false; MAX_SOURCES], in_used: [false; MAX_IN] }),
            out: vec![[0.0; BLOCK]; MAX_OUT].into_boxed_slice(),
            meter_in: [0.0; MAX_IN],
            meter_grp: [0.0; MAX_GROUPS],
            meter_grp_src: [0.0; MAX_GROUPS],
            stem_meter: StemMeter { uid: 0, count: 0, peaks: [0.0; MAX_SONG_PARTS] },
            meter_out: [0.0; MAX_OUT],
            meter_misc: [0.0; 5],
            meter_blocks: 0,
            fade_out: None,
            fade_gain: [1.0; BLOCK],
            ramp_buf: [1.0; BLOCK],
            pcm: [0; 2 * BLOCK],
        })
    }

    /// Records a report for the control thread. One the ring cannot take is counted, and this block's end sends the
    /// machine's whole state instead, so the desk's mirror is rebuilt and never drifts (CORE-API 11, 2026-11-30).
    fn report(&mut self, rep: Report) {
        if self.q.reports.push(rep).is_err() {
            self.drops += 1;
        }
        self.shared.wake_control();
    }

    /// Sends the machine's state to the control thread when a report was lost since the last snapshot (CORE-API 11,
    /// 2026-11-30). Called at the end of a block: that block's reports are in it, later ones carry a later `at`.
    fn snapshot(&mut self) {
        if self.drops == self.snapshot_drops {
            return;
        }
        let snap = Snapshot {
            machine: self.machine.clone(),
            catalogs: self.catalogs,
            kept: self.kept.clone(),
            applied_seq: self.applied_seq,
            drops: self.drops,
        };
        match self.q.snapshot.push(snap) {
            Ok(()) => self.snapshot_drops = self.drops,
            // The ring still holds the last one: this one goes back as trash, never freed on the audio thread.
            Err(rtrb::PushError::Full(snap)) => self.dispose(Trash::Snapshot(snap)),
        }
    }

    fn dispose(&mut self, t: Trash) {
        if let Err(rtrb::PushError::Full(t)) = self.q.trash.push(t) {
            // Never free on the audio thread: a full trash ring leaks instead.
            std::mem::forget(t);
        }
    }

    /// Applies every queued message (a block boundary).
    pub(crate) fn drain(&mut self) {
        while let Ok(msg) = self.q.rx.pop() {
            self.apply(msg);
        }
    }

    /// A save never changes the audio of a song that has begun (CORE-API 11, 2026-11-30). The control thread holds the audio
    /// of the songs it knows have begun; one that began since it built this table keeps its audio here, and the report
    /// says so.
    fn keep_begun(&mut self, catalog: &Catalog, songs: &mut SongTable) {
        self.kept.clear();
        for id in self.machine.begun() {
            let (Some(key), Some(old)) = (catalog.song_key(id), self.catalog.song_key(id)) else { continue };
            let (key, old) = (key.0 as usize, old.0 as usize);
            let (Some(new), Some(was)) = (songs.songs.get_mut(key), self.songs.songs.get_mut(old)) else { continue };
            if new.rev != was.rev && !self.kept.contains(&new.rev) {
                std::mem::swap(new, was);
                let _ = self.kept.try_push(new.rev);
            }
        }
    }

    fn bus_mut(&mut self, slot: u8, epoch: u32) -> Option<&mut Bus> {
        self.buses.get_mut(slot as usize)?.as_deref_mut().filter(|b| b.epoch == epoch)
    }

    /// A monitor output goes through safe start and fade-in each time it is patched: its first patch, again after it
    /// was removed, or pointed at another musician's mix (CORE-API 8 and 11, 2026-11-27). A mix that comes onto
    /// outputs restarts its monitor path (silent while ears are faded); an output added to a mix already playing on
    /// another output ramps alone, so that one keeps its level. An output whose patch did not change keeps its level
    /// and the rest of its ramp.
    fn patched(&mut self, table: &mut RoutingTable) {
        let clock = self.clock;
        for route in table.routes.iter_mut() {
            let RouteSrc::Mix { slot, epoch } = route.src else { continue };
            let same = |o: &&OutRoute| {
                o.ch == route.ch && o.stereo == route.stereo && matches!(o.src, RouteSrc::Mix { slot: s, epoch: e } if s == slot && e == epoch)
            };
            if let Some(old) = self.routes.routes.iter().find(same) {
                route.ramp = old.ramp.clone();
                continue;
            }
            let Some(bus) = self.bus_mut(slot, epoch) else { continue };
            if bus.monitored {
                let mut ramp = Envelope::new(bus.safety, false);
                ramp.trigger(EnvelopeTrigger::Join, clock);
                route.ramp = Some(ramp);
            } else {
                start(bus, Listener::Monitor, EnvelopeTrigger::Join, clock);
            }
        }
    }

    fn apply(&mut self, msg: ToAudio) {
        match msg {
            ToAudio::Transport { seq, cmd } => {
                let result = self.machine.apply(&cmd, "", self.clock).map(|_| ());
                self.applied_seq = seq;
                self.report(Report::Applied { seq, at: self.clock, result });
                self.dispose(Trash::Cmd(cmd));
                if let Some(released) = self.machine.take_released() {
                    self.dispose(Trash::Retired(released));
                }
                self.shared.wake_control();
            }
            ToAudio::Catalog { catalog, mut songs, own } => {
                self.machine.set_catalog(catalog.clone());
                self.machine.drop_start_from(own);
                if let Some(released) = self.machine.take_released() {
                    self.dispose(Trash::Retired(released));
                }
                // A save of the song that plays never steps its ears: each part's gain and ramp carry over
                // (CORE-API 11, 2026-11-30).
                swap_songs(&mut songs, &self.songs, &self.pool);
                self.keep_begun(&catalog, &mut songs);
                let old = std::mem::replace(&mut self.catalog, catalog);
                let old_songs = std::mem::replace(&mut self.songs, songs);
                self.dispose(Trash::Catalog(old, old_songs));
                self.catalogs += 1;
                self.report(Report::Catalog { at: self.clock, applied: self.catalogs, kept: self.kept.clone() });
            }
            ToAudio::AddBus { slot, bus } => {
                if let Some(old) = self.buses.get_mut(slot as usize).and_then(|b| b.replace(bus)) {
                    self.dispose(Trash::Bus(old));
                }
            }
            ToAudio::RemoveBus { slot } => {
                if let Some(old) = self.buses.get_mut(slot as usize).and_then(|b| b.take()) {
                    self.dispose(Trash::Bus(old));
                }
            }
            ToAudio::Gains { slot, epoch, gains } => {
                if let Some(bus) = self.bus_mut(slot, epoch) {
                    let tilt_changed = bus.gains.tilt_db != gains.tilt_db;
                    bus.gains = *gains;
                    if tilt_changed {
                        bus.eq.set_param(bus.tilt_index, gains.tilt_db);
                    }
                    bus.set_ceiling();
                }
                self.dispose(Trash::Gains(gains));
            }
            ToAudio::Safety { slot, epoch, safety } => {
                let clock = self.clock;
                if let Some(bus) = self.bus_mut(slot, epoch) {
                    bus.safety = safety;
                    bus.env.set_settings(safety, clock);
                    bus.mon_env.set_settings(safety, clock);
                    bus.set_ceiling();
                }
                // An output's own fade-in takes the new settings like the mix's paths (CORE-API 8 and 11).
                for route in self.routes.routes.iter_mut() {
                    if matches!(route.src, RouteSrc::Mix { slot: s, epoch: e } if s == slot && e == epoch) {
                        if let Some(ramp) = route.ramp.as_mut() {
                            ramp.set_settings(safety, clock);
                        }
                    }
                }
            }
            ToAudio::Trigger { slot, epoch, path, trigger } => {
                let clock = self.clock;
                if let Some(bus) = self.bus_mut(slot, epoch) {
                    start(bus, path, trigger, clock);
                }
            }
            ToAudio::FadeAll => {
                self.ears_faded = true;
                let clock = self.clock;
                for bus in self.buses.iter_mut().flatten() {
                    bus.env.trigger(EnvelopeTrigger::FadeAll, clock);
                    bus.mon_env.trigger(EnvelopeTrigger::FadeAll, clock);
                }
            }
            ToAudio::Unfade => {
                self.ears_faded = false;
                let clock = self.clock;
                for bus in self.buses.iter_mut().flatten() {
                    for (env, joined) in [(&mut bus.env, bus.joined), (&mut bus.mon_env, bus.mon_joined)] {
                        if joined {
                            env.trigger(EnvelopeTrigger::Unfade, clock);
                        } else {
                            *env = Envelope::new(bus.safety, false);
                        }
                    }
                }
            }
            ToAudio::Routing(mut table) => {
                self.patched(&mut table);
                self.src.stereo = table.stereo;
                self.in_used = table.in_used;
                for buf in self.src.inp.iter_mut() {
                    buf.fill(0.0);
                }
                let old = std::mem::replace(&mut self.routes, table);
                self.dispose(Trash::Routing(old));
            }
            ToAudio::Strip { ch, chain } => {
                if let Some(old) = self.strips.get_mut(ch as usize).and_then(|s| std::mem::replace(s, chain)) {
                    self.dispose(Trash::Chain(old));
                }
            }
            ToAudio::StripParam { ch, module, param, value } => {
                if let Some(Some(chain)) = self.strips.get_mut(ch as usize) {
                    chain.set_param(module as usize, param as usize, value);
                }
            }
            ToAudio::StripBypass { ch, module, bypass } => {
                if let Some(Some(chain)) = self.strips.get_mut(ch as usize) {
                    chain.set_bypass(module as usize, bypass);
                }
            }
            ToAudio::FxModule { fx, module } => {
                if let Some(old) = self.fx.get_mut(fx as usize).and_then(|f| f.replace(module)) {
                    self.dispose(Trash::Module(old));
                }
            }
            ToAudio::FxParam { fx, index, value } => {
                if let Some(Some(m)) = self.fx.get_mut(fx as usize) {
                    m.set_param(index as usize, value);
                }
            }
            ToAudio::FxSend { ch, fx, gain } => {
                if let Some(s) = self.fx_send.get_mut(ch as usize) {
                    s[(fx as usize).min(1)][1] = gain;
                }
            }
            ToAudio::GroupLevel { group, gain } => {
                if let Some(l) = self.grp_level.get_mut(group as usize) {
                    *l = gain;
                }
                self.group_target(group as usize);
            }
            ToAudio::GroupMute { group, on } => {
                if let Some(m) = self.grp_mute.get_mut(group as usize) {
                    *m = on;
                }
                self.group_target(group as usize);
            }
            ToAudio::HouseDelay { samples } => self.house.set(samples),
            ToAudio::Solos(table) => {
                let old = std::mem::replace(&mut self.solos, table);
                self.dispose(Trash::Solos(old));
            }
            ToAudio::Pad(msg) => {
                self.pad.apply(msg);
                while let Some(buf) = self.pad.take_trash() {
                    self.dispose(Trash::Pad(buf));
                }
            }
            ToAudio::Cue(msg) => {
                if let Some(old) = self.machine.set_cue_words(msg.words.clone()) {
                    self.dispose(Trash::CueWords(old));
                }
                self.cue.apply(msg);
                self.cue_trash();
            }
            ToAudio::Shutdown => {
                if self.fade_out.is_none() {
                    self.fade_out = Some(FADE_OUT_FRAMES);
                }
            }
        }
    }

    /// Before the core moves into a device callback: every listener path that had joined goes through safe start and
    /// fade-in, or stays silent while `ears_faded` (the control thread's "Fade all ears"; CORE-API 8 and 11, 2026-12-01).
    /// `restart`: the device came back (or changed), so phones resync (ROUTING 1).
    pub(crate) fn prepare_start(&mut self, restart: bool, ears_faded: bool) {
        self.primed = false;
        self.in_frames = 0;
        self.out_frames = 0;
        self.packets_on = true;
        self.disc |= restart;
        // What was asked while no block ran comes before the paths start: a fade still queued must not land on a rise.
        self.drain();
        if ears_faded != self.ears_faded {
            // The full ring could not take it (`Control::push`).
            self.apply(if ears_faded { ToAudio::FadeAll } else { ToAudio::Unfade });
        }
        let clock = self.clock;
        for bus in self.buses.iter_mut().flatten() {
            // The limiter's look-ahead still holds audio from before the restart: clear it so the first frames
            // are not louder than the safe start.
            bus.eq.reset();
            bus.lim.reset();
            bus.mon_lim.reset();
            bus.cur = [[0.0; 2]; MAX_SOURCES];
            if bus.joined {
                bus.env.trigger(EnvelopeTrigger::DeviceRestart, clock);
            }
            if bus.mon_joined {
                bus.mon_env.trigger(EnvelopeTrigger::DeviceRestart, clock);
            }
        }
        // So does the listen limiter's, of a soloed mix.
        self.listen.reset();
        // Every output of a mix comes back with its monitor path's safe start: an output's own fade-in ends here,
        // so it never starts below the safe start.
        for route in self.routes.routes.iter_mut() {
            route.ramp = None;
        }
    }

    /// Renders `blocks` blocks with no device (silent input, output and packets dropped): the transport's stop ramp
    /// after a device loss.
    pub(crate) fn run_offline(&mut self, blocks: usize) {
        self.packets_on = false;
        let mut inp = std::mem::take(&mut self.in_fifo);
        let mut out = std::mem::take(&mut self.out_fifo);
        inp[..BLOCK * MAX_IN].fill(0.0);
        for _ in 0..blocks {
            self.render_block(&inp[..BLOCK * MAX_IN], MAX_IN, 0, &mut out[..BLOCK * MAX_OUT], MAX_OUT, 0, 0);
        }
        self.in_fifo = inp;
        self.out_fifo = out;
        self.packets_on = true;
    }

    fn prime(&mut self, frames: usize) {
        let mut a = frames;
        let mut b = BLOCK;
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let prime = (BLOCK - a.max(1)) % BLOCK;
        self.out_fifo[..prime * MAX_OUT].fill(0.0);
        self.out_frames = prime;
        self.in_frames = 0;
        self.primed = true;
    }

    /// One device callback: any frame count and channel count, buffered into 128-frame engine blocks.
    pub(crate) fn process(&mut self, io: AudioIo<'_>) {
        let t_cb = server_time_us();
        let f = io.frames;
        let (in_ch, out_ch) = (io.in_channels, io.out_channels);
        if f == 0 {
            return;
        }
        if !self.primed {
            self.prime(f);
        }
        let din = in_ch.min(MAX_IN);
        let dout = out_ch.min(MAX_OUT);
        let mut in_fifo = std::mem::take(&mut self.in_fifo);
        let mut out_fifo = std::mem::take(&mut self.out_fifo);
        let out_cap = out_fifo.len() / MAX_OUT;
        let mut done = 0;
        while done < f {
            let n = (f - done).min(CHUNK);
            for i in 0..n {
                let dst = (self.in_frames + i) * MAX_IN;
                let src = (done + i) * in_ch;
                for c in 0..din {
                    in_fifo[dst + c] = io.input.get(src + c).map_or(0.0, |x| bounded(*x, INPUT_MAX));
                }
            }
            self.in_frames += n;
            let mut read = 0;
            while self.in_frames - read >= BLOCK {
                let idx = (done + n) as i64 - (self.in_frames - read) as i64;
                let capture = (t_cb as i64 - (f as i64 - idx) * 1_000_000 / RATE as i64).max(0) as u64;
                if self.out_frames + BLOCK > out_cap {
                    self.shared.fifo_xruns.fetch_add(1, Ordering::Relaxed);
                    self.out_frames = out_cap - BLOCK;
                }
                let at = self.out_frames * MAX_OUT;
                self.render_block(
                    &in_fifo[read * MAX_IN..(read + BLOCK) * MAX_IN],
                    MAX_IN,
                    din,
                    &mut out_fifo[at..at + BLOCK * MAX_OUT],
                    MAX_OUT,
                    dout,
                    capture,
                );
                read += BLOCK;
                self.out_frames += BLOCK;
            }
            let left = self.in_frames - read;
            if read > 0 && left > 0 {
                in_fifo.copy_within(read * MAX_IN..(read + left) * MAX_IN, 0);
            }
            self.in_frames = left;
            let avail = self.out_frames.min(n);
            for i in 0..n {
                let dst = (done + i) * out_ch;
                for c in 0..out_ch {
                    io.output[dst + c] = if i < avail && c < dout { bounded(out_fifo[i * MAX_OUT + c], 1.0) } else { 0.0 };
                }
            }
            if avail < n {
                self.shared.fifo_xruns.fetch_add(1, Ordering::Relaxed);
            }
            let rest = self.out_frames - avail;
            if rest > 0 {
                out_fifo.copy_within(avail * MAX_OUT..(avail + rest) * MAX_OUT, 0);
            }
            self.out_frames = rest;
            done += n;
        }
        self.in_fifo = in_fifo;
        self.out_fifo = out_fifo;
        self.shared.wake_packet();
    }

    #[allow(clippy::too_many_arguments)]
    fn render_block(&mut self, input: &[f32], in_stride: usize, in_ch: usize, output: &mut [f32], out_stride: usize, out_ch: usize, capture_us: u64) {
        self.drain();
        self.shutdown_ramp();
        self.transport();
        // The pad, into the `pads` group's ears and house buffer before its level and mute apply (CORE-API 11).
        self.pad_block();
        self.group_levels();
        self.inputs(input, in_stride, in_ch);
        self.effects();
        self.misc_meters();
        self.house.process(&self.src.grp_house);
        self.mixes(capture_us);
        self.solo();
        self.outputs(output, out_stride, out_ch);
        self.meter_tick();
        self.snapshot();
        self.clock += BLOCK as u64;
        self.disc = false;
        self.shared.rendered_end.store(self.clock, Ordering::Release);
    }

    fn shutdown_ramp(&mut self) {
        if let Some(left) = self.fade_out {
            for (i, g) in self.fade_gain.iter_mut().enumerate() {
                *g = left.saturating_sub(i as u32) as f32 / FADE_OUT_FRAMES as f32;
            }
            self.fade_out = Some(left.saturating_sub(BLOCK as u32));
        }
    }

    /// One block of the pad into the `pads` group's ears and its house buffer (CORE-API 11, 2026-11-30).
    fn pad_block(&mut self) {
        if self.pad.silent() {
            return;
        }
        let Some(group) = self.pad.group() else { return };
        let (pad, src) = (&mut self.pad, &mut self.src);
        let (Some(ear), Some(house)) = (src.grp.get_mut(group as usize), src.grp_house.get_mut(group as usize)) else {
            return;
        };
        pad.render(ear, house);
    }

    /// The gain the house buffer ramps to: the group's house level, times its mute. The ears never see either.
    fn group_target(&mut self, group: usize) {
        let (Some(level), Some(mute), Some(gain)) =
            (self.grp_level.get(group), self.grp_mute.get(group), self.grp_gain.get_mut(group))
        else {
            return;
        };
        gain[1] = if *mute { 0.0 } else { *level };
    }

    /// The transition the machine has due in this block: the audio thread decides it here, from the page pool, so
    /// the next item never starts silent (CORE-API 11, 2026-11-30). The decision goes to the control thread's mirror
    /// at the same sample, as a command does.
    fn transition_decision(&mut self) {
        let Some(due) = self.machine.transition_due(self.clock + BLOCK as u64) else { return };
        let go = self.loaded(due.song, due.start);
        self.machine.decide_transition(go, self.clock);
        self.report(Report::Transition { at: self.clock, go });
        if let Some(released) = self.machine.take_released() {
            self.dispose(Trash::Retired(released));
        }
    }

    /// The start due in this block, or waiting for its audio (CORE-API 11, 2026-11-30): it begins once its first second
    /// is in the page pool, and the mirror begins it at the same sample.
    fn start_decision(&mut self) {
        let Some(due) = self.machine.start_due(self.clock + BLOCK as u64) else { return };
        if self.loaded(due.song, due.start) {
            self.machine.decide_start(self.clock);
            self.report(Report::Start { at: self.clock });
        }
    }

    /// The first second of `song` from `start` is in the page pool.
    fn loaded(&mut self, song: SongKey, start: u64) -> bool {
        let Some(audio) = self.songs.songs.get(song.0 as usize) else { return false };
        let to = (start + READ_AHEAD).min(audio.length);
        self.pool.ready(audio.uid, audio.width as usize, start, to, &mut self.page_hint)
    }

    fn transport(&mut self) {
        self.transition_decision();
        self.start_decision();
        let plan = self.machine.render(self.clock, BLOCK as u32);
        for g in self.src.grp.iter_mut() {
            g.clear();
        }
        for g in self.src.grp_house.iter_mut() {
            g.clear();
        }
        self.src.click.clear();
        self.src.guide.clear();
        self.src.stem.clear();
        let mut heads = 0;
        // The songs the plan played, each once: their parts' ramps move on once for this block, however many runs of
        // one song it planned (a splice's two, a transition's two).
        let mut ran = [0usize; MAX_RUNS];
        let mut n_ran = 0;
        for run in plan.runs.iter() {
            // The meters are the song that plays: a transition's incoming one, also in the block that holds both.
            let meter = (Some(run.song) == plan.main).then_some(&mut self.stem_meter);
            let played = play_run(
                &self.pool,
                &mut self.songs,
                run,
                &mut self.song_buf,
                &mut self.src,
                &mut self.page_hint,
                &self.shared,
                &self.solos,
                meter,
            );
            if let Some((uid, end)) = played {
                let song = run.song.0 as usize;
                if !ran[..n_ran].contains(&song) {
                    ran[n_ran] = song;
                    n_ran += 1;
                }
                if heads < PLAYHEADS {
                    self.pool.set_playhead(heads, uid, end);
                    heads += 1;
                }
            }
        }
        for &song in &ran[..n_ran] {
            if let Some(song) = self.songs.songs.get_mut(song) {
                for part in song.parts.iter_mut() {
                    ramp_block(part);
                }
            }
        }
        for i in heads..PLAYHEADS {
            self.pool.set_playhead(i, 0, 0);
        }
        self.click.render(&plan.clicks, &mut self.src.click);
        // The cue's own gain curve ducks the guide's stems, then its words go in on top of it (CORE-API 11,
        // 2026-11-30 player phase 5).
        self.cue.render(&plan, &mut self.src.guide);
        self.cue_trash();
        if !plan.markers.is_empty() {
            self.shared.wake_control();
        }
    }

    /// The cue packs the cues let go of, back to the control thread.
    fn cue_trash(&mut self) {
        while let Some(pack) = self.cue.take_trash() {
            self.dispose(Trash::CuePack(pack));
        }
    }

    /// Peaks of click, guide, the two effect returns and `house` (for a phone's meters).
    fn misc_meters(&mut self) {
        let src = &self.src;
        for (peak, s) in self.meter_misc.iter_mut().zip([&src.click, &src.guide, &src.fx[0], &src.fx[1], &src.house]) {
            for i in 0..BLOCK {
                *peak = peak.max(s.l[i].abs()).max(s.r[i].abs());
            }
        }
    }

    /// One block of group house levels and mutes (CORE-API 4 and 11, 2026-11-30): the house buffer holds the group's
    /// stems with `house: true`, scaled by its level and mute, ramped over the block so a change never clicks. The ears
    /// and the house are metered separately.
    fn group_levels(&mut self) {
        for (g, gain) in self.grp_gain.iter_mut().enumerate() {
            let [c, t] = *gain;
            let s = &mut self.src.grp_house[g];
            if c == t {
                if c == 1.0 {
                    continue;
                }
                for i in 0..BLOCK {
                    s.l[i] *= c;
                    s.r[i] *= c;
                }
                continue;
            }
            let d = (t - c) / BLOCK as f32;
            for i in 0..BLOCK {
                let k = c + d * (i + 1) as f32;
                s.l[i] *= k;
                s.r[i] *= k;
            }
            *gain = [t, t];
        }
        for g in 0..MAX_GROUPS {
            let (ear, house) = (&self.src.grp[g], &self.src.grp_house[g]);
            let (mut pe, mut ph) = (self.meter_grp_src[g], self.meter_grp[g]);
            for i in 0..BLOCK {
                pe = pe.max(ear.l[i].abs()).max(ear.r[i].abs());
                ph = ph.max(house.l[i].abs()).max(house.r[i].abs());
            }
            self.meter_grp_src[g] = pe;
            self.meter_grp[g] = ph;
        }
        self.src.house.clear();
        for g in self.src.grp_house.iter() {
            for i in 0..BLOCK {
                self.src.house.l[i] += g.l[i];
                self.src.house.r[i] += g.r[i];
            }
        }
    }

    fn inputs(&mut self, input: &[f32], stride: usize, ch_count: usize) {
        for ch in 0..MAX_IN {
            if !self.in_used[ch] {
                continue;
            }
            let stereo = self.src.stereo[ch] && ch + 1 < MAX_IN;
            let width = 1 + stereo as usize;
            for c in 0..width {
                let dc = ch + c;
                let buf = &mut self.src.inp[dc];
                if dc < ch_count {
                    for (i, x) in buf.iter_mut().enumerate() {
                        *x = input[i * stride + dc];
                    }
                } else {
                    buf.fill(0.0);
                }
            }
            if let Some(chain) = self.strips[ch].as_mut() {
                let (a, b) = self.src.inp.split_at_mut(ch + 1);
                let left: &mut [f32] = &mut a[ch];
                let right: Option<&mut [f32]> = if stereo { Some(&mut b[0]) } else { None };
                chain.process(&mut ChainIo { left, right, keys: KeyBus { channels: &[] } });
            }
            let mut peak = self.meter_in[ch];
            for c in 0..width {
                for &x in self.src.inp[ch + c].iter() {
                    peak = peak.max(x.abs());
                }
            }
            self.meter_in[ch] = peak;
        }
    }

    fn effects(&mut self) {
        for k in 0..2 {
            let active = (0..MAX_IN).any(|ch| self.in_used[ch] && self.fx_send[ch][k] != [0.0, 0.0]);
            if active {
                self.fx_idle[k] = 0;
            } else if self.fx_idle[k] < FX_IDLE_BLOCKS {
                self.fx_idle[k] += 1;
            }
            let out = &mut self.src.fx[k];
            out.clear();
            if self.fx_idle[k] >= FX_IDLE_BLOCKS {
                continue;
            }
            for ch in 0..MAX_IN {
                if !self.in_used[ch] {
                    continue;
                }
                let [c, t] = self.fx_send[ch][k];
                if c == 0.0 && t == 0.0 {
                    continue;
                }
                let stereo = self.src.stereo[ch] && ch + 1 < MAX_IN;
                let l = &self.src.inp[ch];
                let r = if stereo { &self.src.inp[ch + 1] } else { l };
                accumulate(out, l, r, [c, c], [t, t]);
                self.fx_send[ch][k][0] = t;
            }
            if let Some(m) = self.fx[k].as_mut() {
                m.process(&mut BlockIo { left: &mut out.l, right: Some(&mut out.r), key: KeyInput::Own });
            }
        }
    }

    fn mixes(&mut self, capture_us: u64) {
        let clock = self.clock;
        let fading_out = self.fade_out.is_some();
        for slot in 0..MAX_MUSICIANS {
            let Some(bus) = self.buses[slot].as_deref_mut() else { continue };
            let epoch = bus.epoch;
            let monitored = self.routes.routes.iter().any(|r| matches!(r.src, RouteSrc::Mix { slot: s, epoch: e } if s as usize == slot && e == epoch));
            mix_bus(bus, &self.src, clock, monitored);
            if fading_out {
                for i in 0..BLOCK {
                    bus.out.l[i] *= self.fade_gain[i];
                    bus.out.r[i] *= self.fade_gain[i];
                }
            }
            // The mix's meter: the louder of its two paths.
            let [mut pl, mut pr] = bus.peak;
            for i in 0..BLOCK {
                pl = pl.max(bus.out.l[i].abs());
                pr = pr.max(bus.out.r[i].abs());
            }
            if monitored {
                for i in 0..BLOCK {
                    pl = pl.max(bus.mon_out.l[i].abs());
                    pr = pr.max(bus.mon_out.r[i].abs());
                }
            }
            bus.peak = [pl, pr];
            let mut gr = bus.lim.meter().gr_max_db[0];
            if monitored {
                gr = gr.max(bus.mon_lim.meter().gr_max_db[0]);
            }
            if gr.is_finite() {
                bus.gr_db = bus.gr_db.max(gr);
            }
            if !self.packets_on || !self.shared.phone_wanted[slot].load(Ordering::Relaxed) {
                continue;
            }
            let mut silent = true;
            for i in 0..BLOCK {
                let l = f32_to_s16(bus.out.l[i]);
                let r = f32_to_s16(bus.out.r[i]);
                self.pcm[2 * i] = l;
                self.pcm[2 * i + 1] = r;
                silent &= l == 0 && r == 0;
            }
            let mut flags = 0;
            if silent {
                flags |= FLAG_SILENCE;
            }
            if bus.env.fading_at(clock) || bus.env.fading_at(clock + BLOCK as u64 - 1) {
                flags |= FLAG_FADE;
            }
            if self.disc {
                flags |= FLAG_DISCONTINUITY;
            }
            let frame = PacketFrame { slot: slot as u8, epoch: bus.epoch, flags, capture_us, pcm: self.pcm };
            if self.q.packets.push(frame).is_err() {
                self.shared.packet_drops.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn solo(&mut self) {
        self.solo_bus.clear();
        if self.solos.is_empty() {
            return;
        }
        for solo in self.solos.iter() {
            if solo.whole_mix {
                let Some((slot, epoch)) = solo.slot else { continue };
                if let Some(b) = self.buses.get(slot as usize).and_then(|b| b.as_deref()).filter(|b| b.epoch == epoch) {
                    // A wired monitor's mix is heard there even with no phone.
                    let mix = if b.monitored { &b.mon_out } else { &b.out };
                    accumulate(&mut self.solo_bus, &mix.l, &mix.r, [1.0, 1.0], [1.0, 1.0]);
                }
                continue;
            }
            let src = solo.src as usize;
            if src >= MAX_SOURCES {
                continue;
            }
            let (l, r, _) = self.src.get(src);
            let g = match solo.slot {
                None => [1.0, 1.0],
                Some((slot, epoch)) => match self.buses.get(slot as usize).and_then(|b| b.as_deref()) {
                    Some(b) if b.epoch == epoch => b.cur[src],
                    _ => continue,
                },
            };
            accumulate(&mut self.solo_bus, l, r, g, g);
        }
        self.listen.process(&mut BlockIo { left: &mut self.solo_bus.l, right: Some(&mut self.solo_bus.r), key: KeyInput::Own });
    }

    fn outputs(&mut self, output: &mut [f32], stride: usize, ch_count: usize) {
        let n = ch_count.min(MAX_OUT);
        for ch in 0..n {
            self.out[ch].fill(0.0);
        }
        let clock = self.clock;
        for route in self.routes.routes.iter() {
            match &route.ramp {
                Some(env) => env_gains(env, clock, &mut self.ramp_buf),
                None => self.ramp_buf.fill(1.0),
            }
            let g = &self.ramp_buf;
            // A mix on a mono output is the average of its sides, so the musician's ceiling holds there too
            // (summed at -3 dB, two sides at the ceiling would be 3 dB over it: our reading of ROUTING 2 and CORE-API 8).
            let mono_gain = if matches!(route.src, RouteSrc::Mix { .. }) { 0.5 } else { MONO_SUM };
            let (l, r, stereo_src): (&[f32; BLOCK], &[f32; BLOCK], bool) = match route.src {
                RouteSrc::Source(i) if (i as usize) < MAX_SOURCES => self.src.get(i as usize),
                RouteSrc::Source(_) => continue,
                RouteSrc::Delayed(g) => match self.house.out.get(g as usize) {
                    Some(s) => (&s.l, &s.r, true),
                    None => continue,
                },
                RouteSrc::DelayedHouse => (&self.house.sum.l, &self.house.sum.r, true),
                RouteSrc::Mix { slot, epoch } => match self.buses.get(slot as usize).and_then(|b| b.as_deref()) {
                    Some(b) if b.epoch == epoch => (&b.mon_out.l, &b.mon_out.r, true),
                    _ => continue,
                },
                RouteSrc::Listen => (&self.solo_bus.l, &self.solo_bus.r, true),
            };
            let ch = route.ch as usize;
            if route.stereo {
                if ch + 1 >= n {
                    continue;
                }
                for i in 0..BLOCK {
                    self.out[ch][i] += l[i] * g[i];
                    self.out[ch + 1][i] += r[i] * g[i];
                }
            } else if ch < n {
                if stereo_src {
                    for i in 0..BLOCK {
                        self.out[ch][i] += (l[i] + r[i]) * mono_gain * g[i];
                    }
                } else {
                    for i in 0..BLOCK {
                        self.out[ch][i] += l[i] * g[i];
                    }
                }
            }
        }
        if self.fade_out.is_some() {
            for buf in self.out[..n].iter_mut() {
                for (x, g) in buf.iter_mut().zip(self.fade_gain.iter()) {
                    *x *= g;
                }
            }
        }
        for ch in 0..n {
            let mut peak = self.meter_out[ch];
            for &x in self.out[ch].iter() {
                peak = peak.max(x.abs());
            }
            self.meter_out[ch] = peak;
        }
        for i in 0..BLOCK {
            let start = (i * stride).min(output.len());
            let end = (start + stride).min(output.len());
            let row = &mut output[start..end];
            for (ch, x) in row.iter_mut().enumerate() {
                *x = if ch < n { self.out[ch][i] } else { 0.0 };
            }
        }
    }

    fn meter_tick(&mut self) {
        self.meter_blocks += 1;
        if self.meter_blocks < METER_BLOCKS {
            return;
        }
        self.meter_blocks = 0;
        let mut mixes = [MixMeter::default(); MAX_MUSICIANS];
        for (slot, bus) in self.buses.iter_mut().enumerate() {
            if let Some(b) = bus {
                mixes[slot] = MixMeter { epoch: b.epoch, left: b.peak[0], right: b.peak[1], gr_db: b.gr_db };
                b.peak = [0.0; 2];
                b.gr_db = 0.0;
            }
        }
        let frame = MeterFrame {
            inputs: self.meter_in,
            groups: self.meter_grp,
            group_sources: self.meter_grp_src,
            stems: self.stem_meter.peaks,
            stem_count: self.stem_meter.count,
            stem_song: self.stem_meter.uid,
            outputs: self.meter_out,
            misc: self.meter_misc,
            mixes,
        };
        let _ = self.q.meters.push(frame);
        self.stem_meter.peaks = [0.0; MAX_SONG_PARTS];
        self.meter_in = [0.0; MAX_IN];
        self.meter_grp = [0.0; MAX_GROUPS];
        self.meter_grp_src = [0.0; MAX_GROUPS];
        self.meter_out = [0.0; MAX_OUT];
        self.meter_misc = [0.0; 5];
        self.shared.wake_control();
    }
}

/// Adds one part of the page into its destinations (a group's ears, and its house too), frames `frame .. frame +
/// len`, at its ramped gain, its pan and the run's fade; returns the loudest sample it added (the part's level, for
/// the engineer's stem meters). One gain step per frame, whatever it feeds, and the same gain for a frame however
/// many runs of the song the block plays.
fn part_add(
    ear: Option<&mut Stereo>,
    house: Option<&mut Stereo>,
    data: &[f32],
    w: usize,
    part: &StemPart,
    frame: usize,
    len: usize,
    fade: &[f32],
) -> f32 {
    let (mut ear, mut house) = (ear, house);
    let (ch, channels) = (part.channel as usize, part.channels as usize);
    let [pl, pr] = part.pan;
    let mut peaks = 0.0f32;
    for i in 0..len {
        let [gl, gr] = gain_at(part, frame + i);
        let base = i * w + ch;
        let x = data[base] * pl * gl * fade[i];
        let y = if channels > 1 { data[base + 1] } else { data[base] } * pr * gr * fade[i];
        for dst in [ear.as_deref_mut(), house.as_deref_mut()].into_iter().flatten() {
            dst.l[frame + i] += x;
            dst.r[frame + i] += y;
        }
        peaks = peaks.max(x.abs()).max(y.abs());
    }
    peaks
}

/// Adds one part of the page into the solo bus at unity gain, its pan applied: a stem is soloed before its level
/// (CORE-API 11, 2026-11-30).
fn part_solo(dst: &mut Stereo, data: &[f32], w: usize, part: &StemPart, frame: usize, len: usize, fade: &[f32]) {
    let (ch, channels) = (part.channel as usize, part.channels as usize);
    let [pl, pr] = part.pan;
    for i in 0..len {
        let base = i * w + ch;
        let x = data[base];
        let y = if channels > 1 { data[base + 1] } else { x };
        dst.l[frame + i] += x * pl * fade[i];
        dst.r[frame + i] += y * pr * fade[i];
    }
}

/// One frame of a part's ramp: the gain at block frame `i` (CORE-API 11, 2026-11-30: per sample, no step). A block's
/// runs of one song read the same gain for the same frame; the ramp moves on once, after all of them (`ramp_block`).
fn gain_at(part: &StemPart, i: usize) -> [f32; 2] {
    if part.left == 0 {
        return part.gain;
    }
    let k = (i as u32 + 1).min(part.left);
    if k == part.left {
        return part.target_gain;
    }
    [part.gain[0] + part.step[0] * k as f32, part.gain[1] + part.step[1] * k as f32]
}

/// The end of a rendered block for a part of a song the plan played: its ramp moves on by the block, or by what is
/// left of it. Once per block, whatever number of runs of that song the block planned (CORE-API 11, 2026-11-30).
fn ramp_block(part: &mut StemPart) {
    if part.left == 0 {
        return;
    }
    let k = (BLOCK as u32).min(part.left);
    part.gain[0] += part.step[0] * k as f32;
    part.gain[1] += part.step[1] * k as f32;
    part.left -= k;
    if part.left == 0 {
        part.gain = part.target_gain;
    }
}

/// The gain a part ramps to, and the length of that ramp: down or mute 10 ms, up or un-mute 250 ms.
fn ramp_to(part: &mut StemPart, target: [f32; 2]) {
    if part.target_gain == target {
        return;
    }
    part.target_gain = target;
    if !part.live {
        part.gain = target;
        part.left = 0;
        part.step = [0.0; 2];
        return;
    }
    let loudness = |g: [f32; 2]| g[0].abs() + g[1].abs();
    let frames = if loudness(target) < loudness(part.gain) { STEM_DOWN_FRAMES } else { STEM_UP_FRAMES };
    part.step = [(target[0] - part.gain[0]) / frames as f32, (target[1] - part.gain[1]) / frames as f32];
    part.left = frames;
}

/// Carries each part's gain and ramp from the song table the audio thread had to the new one, for the same song
/// (`uid`): a save of a level, a mute or anything else never makes a step, and a ramp under way goes on. A part whose
/// channels moved is a new page and starts at its own gain, and so does a song that no run of the last block played: it
/// starts at the level it has now, never at the one before it.
fn swap_songs(new: &mut SongTable, old: &SongTable, pool: &PagePool) {
    for song in new.songs.iter_mut().filter(|s| pool.plays(s.uid)) {
        let Some(was) = old.songs.iter().find(|s| s.uid == song.uid) else { continue };
        for (part, before) in song.parts.iter_mut().zip(was.parts.iter()) {
            if part.channel != before.channel || part.channels != before.channels || part.live != before.live {
                continue;
            }
            let want = part.gain;
            part.gain = before.gain;
            part.step = before.step;
            part.left = before.left;
            part.target_gain = before.target_gain;
            ramp_to(part, want);
        }
    }
}

/// Peaks of one run's stems since the last meter push: part `i`'s, of the song `uid`.
struct StemMeter {
    uid: u32,
    count: u8,
    peaks: [f32; MAX_SONG_PARTS],
}

/// Plays one stem run of the plan: its page frames, then every part into its target with its gain, pan and ramp;
/// returns the song uid and where the run ends (a playhead). `meter`, which only the playing song's runs get,
/// collects the peaks of its stems.
fn play_run(
    pool: &PagePool,
    songs: &mut SongTable,
    run: &StemRun,
    buf: &mut [f32],
    src: &mut Sources,
    hint: &mut usize,
    shared: &Shared,
    solos: &SoloTable,
    meter: Option<&mut StemMeter>,
) -> Option<(u32, u64)> {
    let song = songs.songs.get_mut(run.song.0 as usize)?;
    let w = song.width as usize;
    let len = run.len as usize;
    let frame = run.frame as usize;
    let uid = song.uid;
    if len == 0 || frame + len > BLOCK || w > buf.len() / BLOCK {
        return None;
    }
    let end = run.position + len as u64;
    if w == 0 {
        return Some((uid, end));
    }
    let data = &mut buf[..len * w];
    if !pool.read(uid, w, run.position, song.length, data, hint) {
        shared.underruns.fetch_add(1, Ordering::Relaxed);
    }
    // The group buses and the click and guide buses each have their own gain: a transition fades a song's groups
    // while its click hands over in 50 ms (CORE-API 11, 2026-11-30).
    let mut tracks = [0.0f32; BLOCK];
    let mut click_guide = [0.0f32; BLOCK];
    for i in 0..len {
        tracks[i] = run.gain_at(i as u32, run.len);
        click_guide[i] = run.click_gain_at(i as u32, run.len);
    }
    let mut meter = meter;
    if let Some(m) = meter.as_deref_mut() {
        m.uid = uid;
        m.count = song.parts.len().min(MAX_SONG_PARTS) as u8;
    }
    for (index, part) in song.parts.iter().enumerate() {
        if part.channel as usize + part.channels as usize > w {
            break;
        }
        // A group's ears take every stem of the group; its house only a stem with `house: true` (CORE-API 4).
        let (ear, house): (Option<&mut Stereo>, Option<&mut Stereo>) = match part.target {
            BusTarget::Click => (Some(&mut src.click), None),
            BusTarget::Guide => (Some(&mut src.guide), None),
            BusTarget::Group(g) => match src.grp.get_mut(g as usize) {
                Some(s) => (Some(s), None),
                None => continue,
            },
            BusTarget::GroupHouse(g) => match (src.grp.get_mut(g as usize), src.grp_house.get_mut(g as usize)) {
                (Some(e), Some(h)) => (Some(e), Some(h)),
                _ => continue,
            },
        };
        // Click and guide ride their own curve; every other bus the group buses' one.
        let fade = match part.target {
            BusTarget::Click | BusTarget::Guide => &click_guide[..len],
            BusTarget::Group(_) | BusTarget::GroupHouse(_) => &tracks[..len],
        };
        let peaks = part_add(ear, house, data, w, part, frame, len, fade);
        if let Some(m) = meter.as_mut().filter(|m| index < m.count as usize) {
            m.peaks[index] = m.peaks[index].max(peaks);
        }
        if solos.iter().any(|s| s.stem == Some((uid, index as u16))) {
            part_solo(&mut src.stem, data, w, part, frame, len, fade);
        }
    }
    Some((uid, end))
}

/// One musician's mix for this block: sends, tone EQ, master, then per listener path its safety envelope and limiter
/// (CORE-API 7, 8). The monitor path runs only while the mix is on an output (`monitored`).
fn mix_bus(bus: &mut Bus, src: &Sources, clock: u64, monitored: bool) {
    bus.out.clear();
    for s in 0..MAX_SOURCES {
        let to = bus.gains.send[s];
        let from = bus.cur[s];
        if to == [0.0; 2] && from == [0.0; 2] {
            continue;
        }
        let (l, r, _) = src.get(s);
        accumulate(&mut bus.out, l, r, from, to);
        bus.cur[s] = to;
    }
    bus.eq.process(&mut BlockIo { left: &mut bus.out.l, right: Some(&mut bus.out.r), key: KeyInput::Own });
    let (m0, m1) = (bus.master, bus.gains.master);
    let dm = (m1 - m0) / BLOCK as f32;
    for i in 0..BLOCK {
        let g = m0 + dm * (i + 1) as f32;
        bus.out.l[i] *= g;
        bus.out.r[i] *= g;
    }
    bus.master = m1;
    if monitored {
        if !bus.monitored {
            // Back on an output after a time off it: what the limiter's look-ahead still holds is old audio.
            bus.mon_lim.reset();
        }
        bus.mon_out.l = bus.out.l;
        bus.mon_out.r = bus.out.r;
        listener_path(&bus.mon_env, &mut bus.env_buf, &mut bus.mon_out, bus.mon_lim.as_mut(), clock);
    }
    bus.monitored = monitored;
    listener_path(&bus.env, &mut bus.env_buf, &mut bus.out, bus.lim.as_mut(), clock);
}

/// Starts `trigger`'s ramp on one listener path of a mix.
fn start(bus: &mut Bus, path: Listener, trigger: EnvelopeTrigger, clock: u64) {
    let (env, lim, joined) = match path {
        Listener::Phone => (&mut bus.env, &mut bus.lim, &mut bus.joined),
        Listener::Monitor => (&mut bus.mon_env, &mut bus.mon_lim, &mut bus.mon_joined),
    };
    if matches!(trigger, EnvelopeTrigger::Join | EnvelopeTrigger::Reconnect) {
        // The limiter's look-ahead holds this path at its old level: clear it so its first frames are not louder than
        // the safe start. The other path is not touched.
        lim.reset();
        *joined = true;
    }
    env.trigger(trigger, clock);
}

/// The envelope's gain for each sample of the block at `clock`.
fn env_gains(env: &Envelope, clock: u64, buf: &mut [f32; BLOCK]) {
    if env.fading_at(clock) || env.fading_at(clock + BLOCK as u64 - 1) {
        env.fill(clock, buf);
    } else {
        buf.fill(env.gain_at(clock));
    }
}

/// One listener path: its safety envelope, then its limiter at the musician's ceiling.
fn listener_path(env: &Envelope, env_buf: &mut [f32; BLOCK], out: &mut Stereo, lim: &mut dyn Module, clock: u64) {
    env_gains(env, clock, env_buf);
    for i in 0..BLOCK {
        out.l[i] *= env_buf[i];
        out.r[i] *= env_buf[i];
    }
    lim.process(&mut BlockIo { left: &mut out.l, right: Some(&mut out.r), key: KeyInput::Own });
}

/// A device's sample: held at `max`, and silence for one that is not a number (CORE-API 11, 2026-12-01). The first step
/// of every input (`INPUT_MAX`, before anything reads it) and the last step of every output (full scale).
#[inline]
fn bounded(x: f32, max: f32) -> f32 {
    if x.is_nan() { 0.0 } else { x.clamp(-max, max) }
}

/// Holds the core inside a device callback; when the backend drops the callback (stop, failure), the core goes
/// back to the control thread with all its state.
pub(crate) struct CoreCell {
    core: Option<Box<Core>>,
    home: std::sync::mpsc::Sender<Box<Core>>,
}

impl CoreCell {
    pub(crate) fn new(core: Box<Core>, home: std::sync::mpsc::Sender<Box<Core>>) -> Self {
        CoreCell { core: Some(core), home }
    }

    pub(crate) fn process(&mut self, io: AudioIo<'_>) {
        match self.core.as_mut() {
            Some(core) => core.process(io),
            None => io.output.fill(0.0),
        }
    }
}

impl Drop for CoreCell {
    fn drop(&mut self) {
        if let Some(core) = self.core.take() {
            let _ = self.home.send(core);
        }
    }
}
