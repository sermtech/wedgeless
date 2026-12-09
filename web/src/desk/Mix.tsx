// Mix page: the monitor console (desktop-NOTES "Mix console v2"): musician picker, overview bar, strips, returns, master, inspector.

import { useCallback, useContext, useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import type { FxName, Mix, Patch, PatchInput } from "../core/protocol";
import { Inspector, modOf } from "./Inspector";
import type { Insp } from "./Inspector";
import { eqMoves } from "./modules";
import { Fader, Icon, Meter, NavCtx, Page, ROLE_NAME, Slider, SoloCtx, avatarCss, colorCss, dbToPos, useCmd, useDesk, useMeters } from "./ui";
import type { MeterPick } from "./ui";

const CHIPS: [string, string][] = [["cut", "Cut"], ["gate", "Gate"], ["eq", "EQ"], ["comp", "Comp"]];
/** two or three letters for an overview tile: "Backing vocals" is BV, "Drums" is Dr */
const shortName = (name: string) => { const w = name.split(/\s+/).filter((x) => /^[A-Za-z0-9]/.test(x) && !/^(and|of|the)$/i.test(x)); return w.length > 1 ? w.slice(0, 3).map((x) => x[0]!.toUpperCase()).join("") : name.slice(0, 2); };

const panWord = (p: number) => (Math.abs(p) < 0.03 ? "Centre" : (p < 0 ? "Left " : "Right ") + Math.round(Math.abs(p) * 100));

/**
 * Solo plays only on a listen output (ROUTING section 2): the patch with the PC headphones as ONE stereo listen output on
 * `out` and `out + 1`, source `solo`; every older listen row goes in the same patch (CORE-API section 11).
 * The Mix page only offers it when no listen output exists; the Routing page uses it to move the headphones.
 */
export const withListen = (p: Patch, out: number): Patch => {
  const { confirmed: _drop, ...rest } = p;
  return { ...rest, outputs: [...rest.outputs.filter((o) => o.kind !== "listen"), { out, stereo: true, kind: "listen", source: "solo" }] };
};

/** the meter of one stem group, from the meters store */
const groupMeter = (id: string): MeterPick => (m) => m.groups[id] ?? null;

/** the limiter's readout: it moves 15 times a second, so it reads the meters store on its own */
function LimiterReadout({ id }: { id: string }) {
  const meters = useMeters();
  const gr = meters.limiter_gr[id] ?? 0;
  return (
    <div className="gr" aria-label="Limiter gain reduction"><Meter db={gr === 0 ? null : -60 + Math.min(60, gr * 5)} className="gr" flat /><small>{gr === 0 ? "Limiter idle" : "Limiter " + gr.toFixed(1) + " dB"}</small></div>
  );
}

/** thin strips: on a song with many channels, half-width strips put twice as many faders in view */
const THIN_KEY = "wedgeless.thin_strips";
const readThin = () => globalThis.localStorage?.getItem(THIN_KEY) === "1";

export function MixPage() {
  const { api, snap, state } = useDesk();
  const cmd = useCmd();
  const nav = useContext(NavCtx);
  const solo = useContext(SoloCtx);
  const [insp, setInsp] = useState<Insp>(null);
  const [thin, setThin] = useState(readThin);
  const toggleThin = () => {
    const on = !thin;
    setThin(on);
    globalThis.localStorage?.setItem(THIN_KEY, on ? "1" : "0");
  };
  const musicians = state.musicians;
  const id = nav.musician && state.mixes[nav.musician] ? nav.musician : musicians[0]?.id ?? null;
  const mix: Mix | undefined = id ? state.mixes[id] : undefined;
  const inputs = state.patch.inputs;
  const anySolo = solo.solos.length > 0;
  const numbers = nav.numbers;

  // every Solo press is silent with no listen output, so say it here, where Solo is, and offer the fix
  const patch = state.patch;
  const devOut = snap.catalog.devices.find((d) => d.driver === patch.device.driver && d.name === patch.device.output_name)?.outputs ?? null;
  const usedOuts = new Set(patch.outputs.flatMap((o) => (o.stereo ? [o.out, o.out + 1] : [o.out])));
  /** the first stereo pair of the device that no output uses, or null */
  const freePair = (): number | null => {
    for (let n = 1; devOut !== null && n + 1 <= devOut; n += 2) if (!usedOuts.has(n) && !usedOuts.has(n + 1)) return n;
    return null;
  };

  // the strips row scrolls sideways: show what is hidden on each side of it
  const row = useRef<HTMLDivElement>(null);
  const [cue, setCue] = useState({ back: false, more: false });
  const measure = useCallback(() => {
    const el = row.current;
    if (!el) return;
    const max = el.scrollWidth - el.clientWidth;
    setCue((c) => {
      const next = { back: el.scrollLeft > 8, more: el.scrollLeft < max - 8 };
      return c.back === next.back && c.more === next.more ? c : next;
    });
  }, []);
  useEffect(() => {
    const el = row.current;
    if (!el) return;
    el.addEventListener("scroll", measure);
    window.addEventListener("resize", measure);
    return () => { el.removeEventListener("scroll", measure); window.removeEventListener("resize", measure); };
  }, [measure]);
  useEffect(() => { measure(); });
  /** one more screen of strips, left or right */
  const page = (dir: 1 | -1) => {
    const el = row.current;
    if (!el) return;
    el.scrollLeft = Math.max(0, el.scrollLeft + dir * Math.max(240, Math.round(el.clientWidth * 0.9)));
    measure();
  };

  const toggleMe = (src: string) => {
    if (!id || !mix) return;
    void cmd(() => api.setMixMe(id, mix.me.includes(src) ? mix.me.filter((s) => s !== src) : [...mix.me, src]));
  };
  const scrollTo = (n: number | string) => {
    const el = document.querySelector(`[data-strip="${n}"]`) as HTMLElement | null;
    const still = globalThis.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    el?.scrollIntoView?.({ inline: "center", block: "nearest", behavior: still ? "auto" : "smooth" });
    el?.classList.add("flash");
    setTimeout(() => el?.classList.remove("flash"), 900);
  };
  const buttons = (src: string, name: string, mute: boolean, soloOn: boolean, me?: boolean) => id && (
    <div className="sbtns">
      {me !== undefined && <button className={"me" + (me ? " on" : "")} aria-pressed={me} title={"Mark as this musician's own sound (More me raises it)"} onClick={() => toggleMe(src)}>Me</button>}
      <button aria-pressed={soloOn} className={"solo-btn" + (soloOn ? " on" : "")} aria-label={"Solo " + name} title="Hear it on the PC headphones only" onClick={() => solo.toggle(src, id)}>{thin ? "S" : "Solo"}</button>
      <button aria-pressed={mute} className={"mute-btn" + (mute ? " on" : "")} aria-label={"Mute " + name} onClick={() => void cmd(() => api.setMixMute(id, src, !mute))}>{thin ? "M" : "Mute"}</button>
    </div>
  );

  const strip = (inp: PatchInput) => {
    if (!id || !mix) return null;
    const src = "in:" + inp.in;
    const s = mix.sends[src];
    if (!s) return null;
    const doc = state.strips[String(inp.in)];
    const soloOn = solo.isSolo(src, id);
    const isMe = mix.me.includes(src);
    const sel = insp?.kind === "ch" && insp.input === inp.in;
    const color = colorCss(inp.color, inp.role);
    return (
      <div key={inp.in} data-strip={inp.in} style={{ "--c": color } as React.CSSProperties}
        className={"strip" + (isMe ? " isme" : "") + (sel ? " sel" : "") + (soloOn ? " solo" : "") + (anySolo && !soloOn ? " dim" : "") + (s.mute ? " muted" : "")}
        aria-label={`Channel ${inp.in} ${inp.name}`}>
        {isMe && <span className="meb">Me</span>}
        {inp.stereo && <span className="stb">stereo</span>}
        <button className="cn" aria-label={inp.name + " processing"} title="Open this channel's processing" onClick={() => setInsp({ kind: "ch", input: inp.in, section: "trim" })}>
          <b><i>{inp.in}</i> {inp.name}</b><small>{ROLE_NAME[inp.role] ?? inp.role}</small>
        </button>
        <div className="chips">
          {CHIPS.map(([m, label]) => {
            const mod = modOf(doc, m);
            // lit = this module changes the sound now (a high-pass with no slope does nothing)
            const p = mod?.params ?? {};
            const lit = mod?.activity === "active" && (m !== "cut" || Number(p.hp_slope ?? 0) > 0 || Number(p.lp_slope ?? 0) > 0) && (m !== "eq" || eqMoves(p));
            return <button key={m} className={"chipbtn" + (lit ? " lit" : "")} aria-pressed={lit} aria-label={`${inp.name} ${label} settings`}
              onClick={() => setInsp({ kind: "ch", input: inp.in, section: m })}>{label}</button>;
          })}
        </div>
        <div className="pan" title={"Pan: " + panWord(s.pan)}><span>L</span>
          <Slider className="centre" label={inp.name + " pan"} value={s.pan} min={-1} max={1} step={0.05} text={panWord(s.pan)} onReset={() => void cmd(() => api.setMixPan(id, src, 0))} onChange={(v) => void cmd(() => api.setMixPan(id, src, v))} />
          <span>R</span></div>
        <Fader label={inp.name} db={s.db} numbers={numbers} thin={thin} meter={(m) => m.inputs[String(inp.in)] ?? null} color={color} muted={s.mute}
          onChange={(db) => void cmd(() => api.setMixSend(id, src, db))} />
        {buttons(src, inp.name, s.mute, soloOn, isMe)}
      </div>
    );
  };

  /** a strip with no processing: an effect return, a stem group, the click or the guide (what the musician hears of them) */
  const aux = (key: string, src: string, name: string, label: string, color: string, o: { meter?: MeterPick; chip?: ReactNode; kind: string; sub: string }) => {
    if (!id || !mix) return null;
    const s = mix.sends[src];
    if (!s) return null;
    const soloOn = solo.isSolo(src, id);
    return (
      <div key={key} data-strip={key} style={{ "--c": color } as React.CSSProperties}
        className={"strip aux " + o.kind + (soloOn ? " solo" : "") + (anySolo && !soloOn ? " dim" : "") + (s.mute ? " muted" : "")} aria-label={label}>
        <div className="cn"><b>{name}</b>{o.sub && <small>{o.sub}</small>}</div>
        <div className="chips one">{o.chip}</div>
        <Fader label={name === "Reverb" || name === "Delay" ? name + " return" : name} db={s.db} numbers={numbers} thin={thin} meter={o.meter} color={color} muted={s.mute} onChange={(db) => void cmd(() => api.setMixSend(id, src, db))} />
        {buttons(src, name, s.mute, soloOn)}
      </div>
    );
  };
  const ret = (fx: FxName) => aux(fx, "fx:" + fx, fx === "reverb" ? "Reverb" : "Delay", (fx === "reverb" ? "Reverb" : "Delay") + " return", "var(--info)",
    { kind: "fxs", sub: "Return", chip: <button className="chipbtn lit" aria-label={(fx === "reverb" ? "Reverb" : "Delay") + " sound: " + state.fx[fx].flavor} onClick={() => setInsp({ kind: "fx", fx })}>{state.fx[fx].flavor}</button> });
  const groups = snap.catalog.library.groups;
  const music: { key: string; src: string; name: string; label: string; meter?: MeterPick; sub: string }[] = [
    ...groups.map((g) => ({ key: "grp:" + g.id, src: "grp:" + g.id, name: g.name, label: g.name + " stem group", meter: groupMeter(g.id), sub: "" })),
    { key: "click", src: "click", name: "Click", label: "Click strip", sub: "Ears only" },
    { key: "guide", src: "guide", name: "Guide", label: "Guide strip", sub: "Ears only" },
  ];
  // the strips that stay in view at the left of the console (the owner): the click is the fader a PC person changes most,
  // the guide and the sound this musician marked Me next to it; the rest scroll, in their order, without them
  const ears = music.filter((m) => m.key === "click" || m.key === "guide");
  const stems = music.filter((m) => m.key !== "click" && m.key !== "guide");
  const meMarked = inputs.filter((i) => mix?.me.includes("in:" + i.in));
  const scrolled = inputs.filter((i) => !mix?.me.includes("in:" + i.in));

  if (!id || !mix) {
    return (
      <Page title="No mix to show yet">
        <div className="emptyst"><Icon n="mix" /><h3>Add a musician first</h3><p>Each musician has a mix of their own. Add them on the Musicians page, then set their mix here.</p>
          <button className="primary" onClick={() => nav.go("musicians")}>Open Musicians</button></div>
      </Page>
    );
  }
  const who = musicians.find((m) => m.id === id)!;
  const pair = patch.outputs.some((o) => o.kind === "listen") ? null : freePair();
  const soloMix = solo.isSolo("mix:" + id, null);
  return (
    <Page title={who.name + "'s ear"} sub={`${who.name}'s own mix. Processing in the inspector applies to every phone.`} wide>
      <div className="whor" role="group" aria-label="Musician">
        {/* drawn last in the row (CSS order): the sentence that says what this console is */}
        <p className="mxh"><b>{who.name}'s ear.</b> Each fader is how loud that sound is in {who.name}'s phone only. The long mark is the normal level. Solo plays on the PC headphones and never changes a phone.</p>
        {musicians.map((m) => (
          <button key={m.id} aria-pressed={m.id === id} className={"who" + (m.id === id ? " on" : "") + (m.joined ? "" : " away")} onClick={() => nav.pick(m.id)}>
            <span className="av sm" style={{ background: avatarCss(m.id) }} aria-hidden="true">{m.name.slice(0, 1).toUpperCase()}</span>
            <span><b>{m.name}</b><small><span className={"dot " + (m.joined ? "ok" : "")} />{m.joined ? "Listening" : "Not joined yet"}</small></span>
          </button>
        ))}
              </div>
      {!who.joined && <p className="mxw" role="note"><Icon n="info" />{who.name} has not joined yet: the mix is saved and waits for the phone.</p>}
      {!patch.outputs.some((o) => o.kind === "listen") && (pair !== null
        ? <p className="banner warn" role="note"><Icon n="ear" /><span>Solo has nowhere to play: no output is set to listen (the PC headphones).</span>
            <button onClick={() => void cmd(() => api.setRouting(withListen(patch, pair)))}>Listen on outputs {pair}-{pair + 1}</button></p>
        : <p className="banner warn" role="note"><Icon n="ear" /><span>Free two outputs on the Routing page for listening.</span>
            <button onClick={() => nav.go("routing")}>Open Routing</button></p>)}
      <div className="overview" aria-label="Channel overview">
        {([
          ["Desk channels", inputs.map((i) => ({ key: String(i.in), src: "in:" + i.in, name: i.in + " " + i.name, short: String(i.in), css: colorCss(i.color, i.role) }))],
          ["Tracks", music.map((m) => ({ key: m.key, src: m.src, name: m.name, short: m.key === "click" ? "Clk" : m.key === "guide" ? "Gde" : shortName(m.name), css: m.key === "click" || m.key === "guide" ? "var(--warn)" : "var(--trk)" }))],
          ["Effects", [{ key: "reverb", src: "fx:reverb", name: "Reverb", short: "Rev", css: "var(--info)" }, { key: "delay", src: "fx:delay", name: "Delay", short: "Dly", css: "var(--info)" }]],
        ] as [string, { key: string; src: string; name: string; short: string; css: string }[]][]).map(([label, tiles]) => (
          <div className="ovg" role="group" aria-label={label + " overview"} key={label} style={{ flexGrow: tiles.length }}>
            {tiles.map((c) => {
              const s = mix.sends[c.src];
              if (!s) return null;
              const me = mix.me.includes(c.src);
              return (
                <button key={c.key} className={"ov" + (s.mute ? " muted" : "") + (solo.isSolo(c.src, id) ? " solo" : "") + (me ? " me" : "")} style={{ "--c": c.css, "--f": s.db === null ? 0 : dbToPos(s.db) } as React.CSSProperties}
                  onClick={() => scrollTo(c.key)} title={c.name + (me ? " (Me)" : "") + (s.mute ? " (muted)" : "")} aria-label={c.name}>
                  <b>{c.short}</b>
                  <i className="nvl"><u /></i>
                </button>
              );
            })}
          </div>
        ))}
        <button className="ovthin thintg" aria-pressed={thin} title="Half-width strips: more channels in view" onClick={toggleThin}>Thin strips</button>
      </div>
      <div className="console">
        <div className={"pinleft" + (thin ? " thin" : "")} role="group" aria-label="Pinned strips">
          {ears.map((m) => aux(m.key, m.src, m.name, m.label, "var(--warn)", { meter: m.meter, kind: "trk", sub: m.sub }))}
          {meMarked.map(strip)}
        </div>
        <div className="stripwrap">
          <div className={"strips" + (thin ? " thin" : "")} ref={row}>
            <section className="sgroup" aria-label="Desk channels">
              <h3 className="sgh">Desk channels</h3>
              <div className="srow">
                {scrolled.map(strip)}
                {inputs.length === 0 && <div className="emptyst small"><p>No desk channels yet. Add them on Inputs.</p><button onClick={() => nav.go("inputs")}>Open Inputs</button></div>}
              </div>
            </section>
            <section className="sgroup" aria-label="Tracks">
              <h3 className="sgh">Tracks <small>from the song's stems</small></h3>
              <div className="srow">{stems.map((m) => aux(m.key, m.src, m.name, m.label, "var(--trk)", { meter: m.meter, kind: "trk", sub: m.sub }))}</div>
            </section>
            <section className="sgroup" aria-label="Effects">
              <h3 className="sgh">Effects</h3>
              <div className="srow">{ret("reverb")}{ret("delay")}</div>
            </section>
          </div>
          {cue.back && <button className="scue back" title="Back to the first strips" onClick={() => page(-1)}><Icon n="back" />Back</button>}
          {cue.more && <button className="scue more" title="Show the next strips" onClick={() => page(1)}>More strips<Icon n="right" /></button>}
        </div>
        {insp && <Inspector insp={insp} setInsp={setInsp} musicianId={id} mix={mix} />}
        <div className="pinned">
          <div className="strip master" aria-label="Master">
            <div className="cn"><b title={who.name + "'s master"}>{who.name}'s master</b><small>What reaches the ear</small></div>
            <small className="ceil-note"><i /> Red line = ceiling</small>
            <Fader label="Master" db={mix.master_db} maxDb={0} numbers={numbers} meter={(m) => m.mixes[id]?.[0] ?? null} meter2={(m) => m.mixes[id]?.[1] ?? null} ceilingDb={mix.ceiling_db}
              onChange={(db) => void cmd(() => api.setMixMaster(id, db))} />
            <LimiterReadout id={id} />
            <div className="tone" role="group" aria-label="Tone">
              {(["warmer", "natural", "brighter"] as const).map((t) => (
                <button key={t} aria-pressed={mix.tone === t} className={mix.tone === t ? "on" : ""} onClick={() => void cmd(() => api.setMixTone(id, t))}>{t}</button>
              ))}
            </div>
            <button aria-pressed={soloMix} className={"solo-btn wide" + (soloMix ? " on" : "")} title={"Hear " + who.name + "'s whole mix on the PC headphones only"} onClick={() => solo.toggle("mix:" + id, null)}>
              Listen to {who.name}'s whole mix
            </button>
            <button aria-pressed={solo.isSolo("house", null)} className={"solo-btn wide" + (solo.isSolo("house", null) ? " on" : "")} title="Hear the house mix on the PC headphones only" onClick={() => solo.toggle("house", null)}>
              Listen to the house
            </button>
            <button className="wide" title={"What Engineer's mix on " + who.name + "'s phone returns to"} onClick={() => void cmd(() => api.setMixDefault(id))}>Save as {who.name}'s default</button>
            <button className="wide quietbtn" onClick={() => setInsp({ kind: "master" })}>Limiter settings</button>
          </div>
        </div>
      </div>
    </Page>
  );
}
