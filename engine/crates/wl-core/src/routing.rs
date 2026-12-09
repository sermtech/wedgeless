//! Patch rules and confirms (ROUTING sections 2-4). The server validates every `routing.set` here, keeps the
//! `ConfirmBook` for click/guide/mix/solo on house outputs, and sends only a `ValidPatch` to the engine.

use crate::types::limits::{CONFIRM_TTL_MS, DEVICE_BLOCKS, HOUSE_DELAY_DEFAULT_MS, HOUSE_DELAY_MS};
use crate::types::{
    Alert, AlertLevel, Confirmation, Device, ErrorCode, MusicianId, OutputKind, Patch, PatchInput, PatchOutput,
    Source, StemGroup, SAMPLE_RATE,
};
use std::collections::{BTreeMap, BTreeSet};

/// Channels of the open device; `None` in `RouteCtx` when no device is open (then only internal rules apply).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceCaps {
    pub inputs: u32,
    pub outputs: u32,
}

/// What a patch is checked against.
#[derive(Clone, Copy, Debug)]
pub struct RouteCtx<'a> {
    pub caps: Option<DeviceCaps>,
    /// library.json groups (`grp:<id>` must be one).
    pub groups: &'a [StemGroup],
    /// Musicians (`mix:<id>` must be one).
    pub musicians: &'a [MusicianId],
}

/// A patch that passed every rule, with its `confirmed` list as the server keeps it. Only this module makes one
/// (and `for_tests` with the `test-support` feature); the engine accepts nothing else.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidPatch(Patch);

impl ValidPatch {
    pub fn patch(&self) -> &Patch {
        &self.0
    }

    pub fn into_patch(self) -> Patch {
        self.0
    }

    /// Wraps a patch without checking it. Tests of other crates only.
    #[cfg(feature = "test-support")]
    pub fn for_tests(patch: Patch) -> Self {
        ValidPatch(patch)
    }
}

/// The outcome of a valid `routing.set`.
#[derive(Clone, Debug, PartialEq)]
pub enum PatchCheck {
    /// Apply it.
    Valid(ValidPatch),
    /// Valid, but these house outputs carry `click`, `guide`, `mix:*` or `solo` without a confirm: reply
    /// `needs_confirm {token, outputs}` and keep the patch in the `ConfirmBook`.
    NeedsConfirm { patch: Patch, outputs: Vec<u32> },
}

/// True for a source that needs a confirm on a house output (ROUTING 2: click, guide, mix:* and solo).
fn needs_confirm(source: &Source) -> bool {
    matches!(source, Source::Click | Source::Guide | Source::Mix(_) | Source::Solo)
}

/// Device channel numbers an input or output uses: n, and n + 1 when stereo (u64: never overflows).
fn channels(n: u32, stereo: bool) -> std::ops::RangeInclusive<u64> {
    let n = n as u64;
    n..=n + stereo as u64
}

/// Every rule of ROUTING 2 except the confirm, in this order: bad_message rules, out_of_range rules, then
/// unknown_source rules per output. The error carries a sentence that names the rule (for the desk).
fn broken(patch: &Patch, ctx: &RouteCtx<'_>) -> Result<(), (ErrorCode, String)> {
    let bad = |what: String| Err((ErrorCode::BadMessage, what));
    let range = |what: String| Err((ErrorCode::OutOfRange, what));
    if patch.schema != 1 {
        return bad("the patch schema must be 1".into());
    }
    // Inputs: a number used twice is bad_message (a stereo input uses two numbers).
    let mut used_in = BTreeSet::new();
    for input in &patch.inputs {
        for n in channels(input.input, input.stereo) {
            if !used_in.insert(n) {
                return bad(format!("input {n} is used twice (a stereo input uses its own number and the next one)"));
            }
        }
    }
    // listen: only `solo`, one stereo output or two mono ones; monitor: only `mix:<id>`.
    let listen: Vec<&PatchOutput> = patch.outputs.iter().filter(|o| o.kind == OutputKind::Listen).collect();
    let listen_stereo = listen.iter().filter(|o| o.stereo).count();
    let listen_ok = (listen_stereo == 0 && listen.len() <= 2) || (listen_stereo == 1 && listen.len() == 1);
    if !listen_ok {
        return bad("listen is one stereo output or two mono ones".into());
    }
    for o in &patch.outputs {
        let ok = match o.kind {
            OutputKind::Listen => o.source == Source::Solo,
            OutputKind::Monitor => matches!(o.source, Source::Mix(_)),
            OutputKind::House => true,
        };
        if !ok {
            return bad(format!("output {} ({:?}) cannot carry {}", o.out, o.kind, o.source));
        }
    }
    if !DEVICE_BLOCKS.contains(&patch.device.block) {
        return range(format!("block {} is not 64, 128 or 256", patch.device.block));
    }
    if !patch.house_delay_ms.is_finite() || !HOUSE_DELAY_MS.contains(&patch.house_delay_ms) {
        return range("the house delay is 0 to 100 ms".into());
    }
    for input in &patch.inputs {
        let inside = |n: u64| n >= 1 && ctx.caps.is_none_or(|c| n <= c.inputs as u64);
        if !channels(input.input, input.stereo).all(inside) {
            let has = ctx.caps.map_or(0, |c| c.inputs);
            return range(format!("input {} is outside the device, which has {has} inputs", input.input));
        }
    }
    let mut used_out = BTreeSet::new();
    for o in &patch.outputs {
        for n in channels(o.out, o.stereo) {
            let inside = n >= 1 && ctx.caps.is_none_or(|c| n <= c.outputs as u64);
            if !inside {
                let has = ctx.caps.map_or(0, |c| c.outputs);
                return range(format!("output {n} is outside the device, which has {has} outputs"));
            }
            if !used_out.insert(n) {
                return range(format!("output {n} is used twice (a stereo output uses its own number and the next one)"));
            }
        }
    }
    let inputs: BTreeSet<u32> = patch.inputs.iter().map(|i| i.input).collect();
    for o in &patch.outputs {
        let known = match &o.source {
            Source::Input(n) => inputs.contains(n),
            Source::Group(g) => ctx.groups.iter().any(|x| &x.id == g),
            Source::Mix(m) => ctx.musicians.iter().any(|x| x == m),
            Source::Click | Source::Guide | Source::Fx(_) | Source::Solo | Source::House => true,
            // A stem is heard on the listen bus only, never on a patch output (CORE-API 11, 2026-11-30).
            Source::Stem(_) => false,
        };
        if !known {
            return Err((ErrorCode::UnknownSource, format!("output {} carries {}, which is not an input, a library group or a musician", o.out, o.source)));
        }
    }
    Ok(())
}

fn check_rules(patch: &Patch, ctx: &RouteCtx<'_>) -> Result<(), ErrorCode> {
    broken(patch, ctx).map_err(|(code, _)| code)
}

/// The sentence that names the rule `patch` breaks (also the one for a patch that carries `confirmed`), or `None`
/// when it passes every rule except the confirm. For the error text of a refused `routing.set`.
pub fn problem(patch: &Patch, ctx: &RouteCtx<'_>) -> Option<String> {
    if patch.confirmed.is_some() {
        return Some("confirmed is written by the server only".into());
    }
    broken(patch, ctx).err().map(|(_, text)| text)
}

/// The confirms of `previous` that still hold for `patch`: the same output number, still a house output with the
/// same source and the same stereo flag (a confirm never widens to a second output number).
fn carried(patch: &Patch, previous: &Patch) -> Vec<Confirmation> {
    confirms(previous)
        .iter()
        .filter(|c| {
            let now = patch.outputs.iter().find(|o| o.out == c.out);
            let then = previous.outputs.iter().find(|o| o.out == c.out);
            match (now, then) {
                (Some(now), Some(then)) => now == then && now.kind == OutputKind::House && now.source == c.source,
                _ => false,
            }
        })
        .cloned()
        .collect()
}

fn with_confirms(mut patch: Patch, list: Vec<Confirmation>) -> Patch {
    patch.confirmed = if list.is_empty() { None } else { Some(list) };
    patch
}

/// House outputs that need a confirm and have none in `list`, in patch order.
fn unconfirmed(patch: &Patch, list: &[Confirmation]) -> Vec<u32> {
    patch
        .outputs
        .iter()
        .filter(|o| o.kind == OutputKind::House && needs_confirm(&o.source))
        .filter(|o| !list.iter().any(|c| c.out == o.out && c.source == o.source))
        .map(|o| o.out)
        .collect()
}

/// Checks a client's patch (ROUTING 2). `previous` is the patch in force: its confirms carry over for outputs whose
/// source did not change (changing an output's source drops its confirm). Errors:
/// - `bad_message`: the client sent `confirmed` (fixture patch-invalid-client-confirmed); schema not 1; a `listen`
///   output with a source other than `solo` or more than one stereo / two mono listen outputs; a `monitor` output
///   with a source other than `mix:<id>`; an input number used twice
/// - `out_of_range`: an output number used twice (a stereo output uses two), or outside the device; an input outside
///   the device; `house_delay_ms` outside 0..100; a device block not 64/128/256
/// - `unknown_source`: a `grp:` not in the library, a `mix:` not a musician, an `in:` not in `inputs`
///
/// Fixtures: patch-valid gives `Valid`; patch-needs-confirm gives `NeedsConfirm` with outputs [9].
pub fn validate(patch: &Patch, ctx: &RouteCtx<'_>, previous: Option<&ValidPatch>) -> Result<PatchCheck, ErrorCode> {
    if patch.confirmed.is_some() {
        return Err(ErrorCode::BadMessage);
    }
    check_rules(patch, ctx)?;
    let kept = previous.map(|p| carried(patch, p.patch())).unwrap_or_default();
    let outputs = unconfirmed(patch, &kept);
    let patch = with_confirms(patch.clone(), kept);
    if outputs.is_empty() {
        Ok(PatchCheck::Valid(ValidPatch(patch)))
    } else {
        Ok(PatchCheck::NeedsConfirm { patch, outputs })
    }
}

/// A saved patch on load (state.json): the same rules, with its own `confirmed` list trusted (confirms that no
/// longer match their output are dropped). When it has confirms, the `alert` (danger) that names them ("click is
/// patched to the house on out 9"). A saved patch with an unconfirmed click/guide/mix/solo on a house output is
/// refused with `needs_confirm` (never applied without a server-recorded confirm).
pub fn load_saved(patch: Patch, ctx: &RouteCtx<'_>) -> Result<(ValidPatch, Option<Alert>), ErrorCode> {
    check_rules(&patch, ctx)?;
    let kept = carried(&patch, &patch);
    if !unconfirmed(&patch, &kept).is_empty() {
        return Err(ErrorCode::NeedsConfirm);
    }
    let alert = (!kept.is_empty()).then(|| Alert {
        level: AlertLevel::Danger,
        text: kept
            .iter()
            .map(|c| format!("{} is patched to the house on out {}", c.source, c.out))
            .collect::<Vec<_>>()
            .join("; "),
    });
    Ok((ValidPatch(with_confirms(patch, kept)), alert))
}

/// The house delay in whole samples (ROUTING 3: rounded). Values outside 0..100 ms are pulled into the range.
pub fn house_delay_samples(ms: f32) -> u32 {
    let ms = if ms.is_finite() { ms.clamp(*HOUSE_DELAY_MS.start(), *HOUSE_DELAY_MS.end()) } else { 0.0 };
    (ms as f64 * SAMPLE_RATE as f64 / 1000.0).round() as u32
}

/// The default patch for a Behringer X32 over X-USB (ROUTING section 4) on `device`: inputs 1-16, outputs 1-8 = the
/// 8 library groups (house), outputs 31-32 = listen (stereo), house delay 8 ms. Input names "Ch 1".."Ch 16" and
/// role "other" are our reading.
pub fn default_x32_patch(device: Device, groups: &[StemGroup]) -> Patch {
    default_patch(device, groups, DeviceCaps { inputs: 32, outputs: 32 })
}

/// The default patch for a device of `caps` channels (CORE-API 11, E2E fix wave), inputs 1-16 (as many as the device
/// has), house delay 8 ms:
/// - 10 or more outputs: the first 8 groups on outputs 1-8 (house) and `listen` stereo on the last two outputs (31-32
///   on an X32)
/// - 2 to 9 outputs: output 1 stereo = `house` (the sum of every group), and `listen` stereo on 3-4 when the device
///   has 4 or more outputs
/// - 1 output: output 1 mono = `house`; no outputs: none (our reading of the contract's gaps)
pub fn default_patch(device: Device, groups: &[StemGroup], caps: DeviceCaps) -> Patch {
    let inputs = (1..=16u32.min(caps.inputs))
        .map(|n| PatchInput { input: n, name: format!("Ch {n}"), role: "other".into(), color: None, stereo: false })
        .collect();
    let house = |out, stereo, source| PatchOutput { out, stereo, kind: OutputKind::House, source };
    let listen = |out| PatchOutput { out, stereo: true, kind: OutputKind::Listen, source: Source::Solo };
    let outputs = match caps.outputs {
        0 => Vec::new(),
        1 => vec![house(1, false, Source::House)],
        2..=9 => {
            let mut v = vec![house(1, true, Source::House)];
            if caps.outputs >= 4 {
                v.push(listen(3));
            }
            v
        }
        n => {
            let mut v: Vec<PatchOutput> =
                groups.iter().take(8).zip(1..).map(|(g, out)| house(out, false, Source::Group(g.id.clone()))).collect();
            v.push(listen(n - 1));
            v
        }
    };
    Patch { schema: 1, device, inputs, outputs, house_delay_ms: HOUSE_DELAY_DEFAULT_MS, confirmed: None }
}

/// A saved patch that no longer fits its device (a channel outside `caps`): the default patch for the device, with
/// the patch's own house delay, and the `danger` alert that says so. `None` when the patch fits (or the failure is
/// not about the device).
pub fn refit(patch: &Patch, ctx: &RouteCtx<'_>) -> Option<(Patch, Alert)> {
    let caps = ctx.caps?;
    let mut probe = patch.clone();
    probe.confirmed = None;
    let (_, why) = broken(&probe, ctx).err()?;
    if broken(&probe, &RouteCtx { caps: None, ..*ctx }).is_err() {
        return None;
    }
    let mut fitted = default_patch(patch.device.clone(), ctx.groups, caps);
    fitted.house_delay_ms = patch.house_delay_ms;
    let alert = Alert {
        level: AlertLevel::Danger,
        text: format!(
            "The saved routing did not fit {} ({} inputs, {} outputs): {why}. Wedgeless made a default routing for it; check the Routing page.",
            patch.device.output_name, caps.inputs, caps.outputs
        ),
    };
    Some((fitted, alert))
}

#[derive(Clone, Debug)]
struct Kept {
    patch: Patch,
    outputs: Vec<u32>,
    issued_ms: u64,
}

/// Pending `needs_confirm` tokens (ROUTING 2): single use, 60 s, valid only for the exact patch they were issued for.
/// Tokens are made by the caller (random); times are the caller's milliseconds. Issuing a token cancels the ones
/// before it (only the latest `needs_confirm` can be confirmed: our reading).
#[derive(Clone, Debug, Default)]
pub struct ConfirmBook {
    kept: BTreeMap<String, Kept>,
}

impl ConfirmBook {
    pub fn new() -> Self {
        Self::default()
    }

    /// Keeps `patch` (from `PatchCheck::NeedsConfirm`) under `token` until `now_ms + 60 s`.
    pub fn issue(&mut self, token: String, patch: Patch, outputs: Vec<u32>, now_ms: u64) {
        self.kept.clear();
        self.kept.insert(token, Kept { patch, outputs, issued_ms: now_ms });
    }

    /// `routing.confirm {token}`: the kept patch with a `Confirmation {out, source, at}` recorded for each output it
    /// needed; the token is used up. `not_found` for an unknown, used or expired token. `at` is the ISO time.
    pub fn redeem(&mut self, token: &str, now_ms: u64, at: &str) -> Result<ValidPatch, ErrorCode> {
        let kept = self.kept.remove(token).ok_or(ErrorCode::NotFound)?;
        if now_ms.saturating_sub(kept.issued_ms) >= CONFIRM_TTL_MS {
            return Err(ErrorCode::NotFound);
        }
        let mut list = kept.patch.confirmed.clone().unwrap_or_default();
        for out in &kept.outputs {
            if let Some(o) = kept.patch.outputs.iter().find(|o| o.out == *out) {
                list.push(Confirmation { out: o.out, source: o.source.clone(), at: at.to_string() });
            }
        }
        Ok(ValidPatch(with_confirms(kept.patch, list)))
    }
}

/// The confirms a patch carries, for the load alert and the desk.
pub fn confirms(patch: &Patch) -> &[Confirmation] {
    patch.confirmed.as_deref().unwrap_or(&[])
}
