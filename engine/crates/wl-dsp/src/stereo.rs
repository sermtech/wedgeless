//! Pure helpers for stereo-aware dynamics: the mid/side matrix, the link blend and the routing table
//! (dsp/CONTRACT.md, Shared DSP helpers). Everything here is audio-safe.
use crate::fastmath;
use crate::keyfilter::KeyFilter;
use crate::model::StereoMode;
use crate::module::{KeyInput, ParamInfo, ParamMeta, Scale, Unit, nearest_step};
use crate::smooth::Smoother;

/// The ramp of the link amount, so a link_pct move never steps.
pub const LINK_RAMP_MS: f32 = 20.0;
pub const FOCUS_STEPS: [f32; 5] = [0.0, 1.0, 2.0, 3.0, 4.0];
pub const LINK_PARAM: ParamInfo = ParamInfo { name: "link_pct", min: 0.0, max: 100.0, default: 100.0 };
pub const FOCUS_PARAM: ParamInfo = ParamInfo { name: "ms_focus", min: 0.0, max: 4.0, default: 0.0 };

/// Focus labels: one per FOCUS_STEPS entry, in order.
const FOCUS_LABELS: [(f32, &str); 5] = [(0.0, "Both"), (1.0, "Mid"), (2.0, "Side"), (3.0, "Mid > Side"), (4.0, "Side > Mid")];

/// How a UI shows link_pct (index 0) and ms_focus (index 1): group "Stereo".
pub fn stereo_param_meta(index: usize) -> ParamMeta {
    if index == 0 {
        ParamMeta { group: "Stereo", ..ParamMeta::new("Link", Unit::Pct, Scale::Linear, 0) }
    } else {
        ParamMeta { group: "Stereo", labels: &FOCUS_LABELS, ..ParamMeta::new("Focus", Unit::None, Scale::Linear, 0) }
    }
}

/// Which mid/side part a MidSide instance acts on, and which part triggers it. Steps 0..4 of ms_focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Both,
    Mid,
    Side,
    MidToSide,
    SideToMid,
}

/// The focus of a param value: the nearest step (a tie goes up); a non-finite value is Both.
pub fn focus_of(value: f32) -> Focus {
    if !value.is_finite() {
        return Focus::Both;
    }
    match nearest_step(&FOCUS_STEPS, value) as u32 {
        1 => Focus::Mid,
        2 => Focus::Side,
        3 => Focus::MidToSide,
        4 => Focus::SideToMid,
        _ => Focus::Both,
    }
}

/// (M, S) = ((L + R) / 2, (L - R) / 2), centre-referenced. Each half is scaled before the sum, so it is finite for
/// every finite pair.
#[inline]
pub fn encode(l: f32, r: f32) -> (f32, f32) {
    (l * 0.5 + r * 0.5, l * 0.5 - r * 0.5)
}

/// Scales mid by g_mid and side by g_side and decodes (L = M + S, R = M - S) in one matrix. Equal gains make q
/// exactly 0, so the result equals l * g, r * g in value.
#[inline]
pub fn apply_ms(l: f32, r: f32, g_mid: f32, g_side: f32) -> (f32, f32) {
    let p = g_mid * 0.5 + g_side * 0.5;
    let q = g_mid * 0.5 - g_side * 0.5;
    (p * l + q * r, q * l + p * r)
}

/// The blend of a component's own reduction toward the linked one: amount 0 (or less) is own, 1 (or more) is linked,
/// both exactly.
#[inline]
pub fn link(own_db: f32, linked_db: f32, amount: f32) -> f32 {
    if amount >= 1.0 {
        linked_db
    } else if amount > 0.0 {
        own_db + amount * (linked_db - own_db)
    } else {
        own_db
    }
}

/// The size of a sample for detection; a sample that is not finite counts as silence.
#[inline]
pub(crate) fn magnitude(x: f32) -> f32 {
    if x.is_finite() { x.abs() } else { 0.0 }
}

/// Stereo dynamics step 2: each component's detection level at sample i. The key filter runs every sample whatever
/// the key: on the component signals x (count of them), on the external key (both levels), or on silence when lost.
#[inline]
pub(crate) fn key_levels(key: KeyInput<'_>, filter: &mut KeyFilter, x: [f32; 2], count: usize, i: usize) -> [f32; 2] {
    match key {
        KeyInput::Own => {
            let f = filter.next(x, count);
            [magnitude(f[0]), magnitude(f[1])]
        }
        KeyInput::External(k) => {
            let f = filter.next([k.get(i).copied().unwrap_or(0.0), 0.0], 1);
            let level = magnitude(f[0]);
            [level, level]
        }
        KeyInput::Lost => {
            filter.next([0.0; 2], count);
            [0.0; 2]
        }
    }
}

/// Stereo dynamics step 6: the applied gain of a component from its weight e and its module gain.
#[inline]
pub(crate) fn weighted(e: f32, gain: f32) -> f32 {
    if e == 1.0 {
        gain
    } else if e == 0.0 {
        1.0
    } else {
        fastmath::db_to_gain(e * fastmath::gain_to_db(gain))
    }
}

/// Each component's apply weight heads for 1.0 while its gain is applied and 0.0 while not.
pub(crate) fn aim_weights(weights: &mut [Smoother; 2], apply: [bool; 2], snap: bool) {
    for (weight, applied) in weights.iter_mut().zip(apply) {
        let target = if applied { 1.0 } else { 0.0 };
        if snap {
            weight.snap(target);
        } else {
            weight.set_target(target);
        }
    }
}

/// How an instance maps its channels to components (component 0 = the linked pair, L or M; 1 = R or S).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Routing {
    pub components: usize,
    /// Whether the gain of component c is applied.
    pub apply: [bool; 2],
    /// The component whose detector drives the gain of component c.
    pub source: [usize; 2],
    /// Whether link_pct blends the two components.
    pub linkable: bool,
    pub mid_side: bool,
}

impl Routing {
    /// The component signals of a frame: (M, S) in mid/side, else (L, R).
    #[inline]
    pub(crate) fn split(&self, l: f32, r: f32) -> [f32; 2] {
        if self.mid_side {
            let (m, s) = encode(l, r);
            [m, s]
        } else {
            [l, r]
        }
    }

    /// Whether each component is detected: the source of some applied component.
    pub(crate) fn detected(&self) -> [bool; 2] {
        [0, 1].map(|c| (0..2).any(|j| self.apply[j] && self.source[j] == c))
    }

    /// Writes one frame from (l, r) and each component's gain: one gain on both channels for one component, else
    /// through the mid/side matrix or per channel.
    #[inline]
    pub(crate) fn write(&self, left: &mut f32, right: Option<&mut f32>, l: f32, r: f32, gains: [f32; 2]) {
        if self.components == 1 {
            *left *= gains[0];
            if let Some(sample) = right {
                *sample *= gains[0];
            }
        } else if self.mid_side {
            let (out_l, out_r) = apply_ms(l, r, gains[0], gains[1]);
            *left = out_l;
            if let Some(sample) = right {
                *sample = out_r;
            }
        } else {
            *left *= gains[0];
            if let Some(sample) = right {
                *sample *= gains[1];
            }
        }
    }
}

/// The routing table of dsp/CONTRACT.md, Shared DSP helpers.
pub fn routing(channels: usize, stereo: StereoMode, focus: Focus) -> Routing {
    let single = Routing { components: 1, apply: [true, false], source: [0, 0], linkable: false, mid_side: false };
    if channels != 2 {
        return single;
    }
    let pair = |apply: [bool; 2], source: [usize; 2], linkable: bool, mid_side: bool| Routing {
        components: 2,
        apply,
        source,
        linkable,
        mid_side,
    };
    match stereo {
        StereoMode::Linked => single,
        StereoMode::DualMono => pair([true, true], [0, 1], true, false),
        StereoMode::MidSide => match focus {
            Focus::Both => pair([true, true], [0, 1], true, true),
            Focus::Mid => pair([true, false], [0, 1], false, true),
            Focus::Side => pair([false, true], [0, 1], false, true),
            Focus::MidToSide => pair([false, true], [0, 0], false, true),
            Focus::SideToMid => pair([true, false], [1, 1], false, true),
        },
    }
}
