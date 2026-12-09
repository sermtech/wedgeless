// Routing page: outputs table with the house confirm dialog (ROUTING section 2), house delay, MIDI ports and map (MIDI.md).

import { useContext, useEffect, useRef, useState } from "react";
import type { MidiMap, MidiMapEntry, Patch, PatchOutput } from "../core/protocol";
import { errorInfo } from "./backend";
import { withListen } from "./Mix";
import { Dialog, Field, Icon, NoticeCtx, NumField, Page, useCmd, useDesk } from "./ui";

/** the server writes `confirmed`; a client that sends it gets bad_message */
const clean = (p: Patch): Patch => {
  const { confirmed: _drop, ...rest } = p;
  return rest;
};
const ACTIONS = [
  "transport.play", "transport.stop", "transport.jump", "transport.loop", "transport.vamp", "setlist.next", "setlist.prev",
  "transport.play_or_stop", "transport.loop_current", "transport.vamp_switch", "transport.jump_next_kind", "setlist.select_by_program",
];

interface Confirm { token: string; outputs: PatchOutput[]; message: string }

export function RoutingPage() {
  const { api, state, snap } = useDesk();
  const cmd = useCmd();
  const post = useContext(NoticeCtx);
  const [confirm, setConfirm] = useState<Confirm | null>(null);
  /** per row: why the headphones cannot go there (CORE-API section 11: never a silent flip back) */
  const [listenWhy, setListenWhy] = useState<Record<number, string>>({});
  const patch = state.patch;
  const groups = snap.catalog.library.groups;
  const sourcesFor = (kind: PatchOutput["kind"]): string[] => {
    const mixes = state.musicians.map((m) => "mix:" + m.id);
    return kind === "listen" ? ["solo"] : kind === "monitor" ? mixes : ["house", ...groups.map((g) => "grp:" + g.id), "click", "guide", ...mixes, "solo"];
  };
  const dev = snap.catalog.devices.find((d) => d.driver === patch.device.driver && d.name === patch.device.output_name);
  const devOut = dev?.outputs ?? null;
  const missing = (o: PatchOutput) => devOut !== null && (o.stereo ? o.out + 1 : o.out) > devOut;
  const gone = patch.outputs.filter(missing);
  const label = (src: string) => src.startsWith("grp:") ? "Group: " + (groups.find((g) => "grp:" + g.id === src)?.name ?? src.slice(4))
    : src.startsWith("mix:") ? "Mix: " + (state.musicians.find((m) => "mix:" + m.id === src)?.name ?? src.slice(4)) : src === "house" ? "Stereo house mix" : src === "click" ? "Click" : src === "guide" ? "Guide" : "Solo (listen bus)";

  const apply = async (outputs: PatchOutput[]) => {
    setListenWhy({});
    const next = { ...clean(patch), outputs };
    try {
      await api.setRouting(next);
      post(null);
    } catch (e) {
      const i = errorInfo(e);
      if (i.code === "needs_confirm" && i.token) {
        setConfirm({ token: i.token, outputs: next.outputs.filter((o) => (i.outputs ?? []).includes(o.out)), message: i.message });
      } else post({ code: i.code, message: i.message });
    }
  };
  const setOut = (i: number, p: Partial<PatchOutput>) => void apply(patch.outputs.map((o, j) => (j === i ? { ...o, ...p } : o)));
  // "Your headphones (Listen)" for output N moves the headphones to N and N+1 as one stereo output, "solo"; when that
  // is not possible nothing is sent and the row says why (CORE-API section 11, the Desk bullet)
  const listenAt = async (i: number) => {
    const o = patch.outputs[i]!;
    const why = (text: string) => { setListenWhy({ [i]: text }); post(null); };
    if (devOut !== null && o.out + 1 > devOut) return why(`Output ${o.out} is the last one: pick an odd output with a free neighbour.`);
    // an older listen row moves with the headphones, so it does not block the neighbour
    const clash = patch.outputs.find((x, j) => j !== i && x.kind !== "listen" && (x.stereo ? [x.out, x.out + 1] : [x.out]).includes(o.out + 1));
    if (clash) return why(`Your headphones need two outputs side by side: output ${o.out + 1} is used by ${clash.kind === "house" ? "the house" : "a wired monitor"}.`);
    const next = withListen({ ...clean(patch), outputs: patch.outputs.filter((_, j) => j !== i) }, o.out);
    try {
      await api.setRouting(next);
      setListenWhy({});
      post(null);
    } catch (e) {
      const err = errorInfo(e);
      setListenWhy({ [i]: err.message });
    }
  };
  const setKind = (i: number, kind: PatchOutput["kind"]) => {
    const o = patch.outputs[i]!;
    if (kind === "listen") return void listenAt(i);
    setOut(i, { kind, source: sourcesFor(kind).includes(o.source) ? o.source : sourcesFor(kind)[0]! });
  };
  const addOutput = () => {
    const used = new Set(patch.outputs.flatMap((o) => (o.stereo ? [o.out, o.out + 1] : [o.out])));
    let n = 1;
    while (used.has(n)) n++;
    if (n > (devOut ?? 64)) return post({ code: "out_of_range", message: "Every output of this device is already used." });
    void apply([...patch.outputs, { out: n, stereo: false, kind: "house", source: devOut !== null && devOut < 10 ? "house" : "grp:" + groups[0]!.id }]);
  };
  // 2 to 9 outputs: one stereo mix of all the stem groups on outputs 1-2 (CORE-API section 11); other rows stay when they still fit
  const houseMix = () => void apply([{ out: 1, stereo: true, kind: "house", source: "house" }, ...patch.outputs.filter((o) => o.kind !== "house" && !missing(o) && o.out > 2)]);

  return (
    <Page title="Where each sound goes" sub="Each row is one output of the audio device. Click, guide and phone mixes never reach the house without your confirm.">
      <section className="card" aria-label="Outputs">
        <h3>Outputs</h3>
        {devOut !== null && <p className="sub">This device has {devOut} {devOut === 1 ? "output" : "outputs"}.</p>}
        {gone.length > 0 && <p className="banner warn" role="status">{gone.length === 1 ? "Output" : "Outputs"} {gone.map((o) => o.out).join(", ")} {gone.length === 1 ? "is" : "are"} not on this device, so nothing plays there.</p>}
        <table className="tbl">
          <thead><tr><th>Output</th><th>Stereo pair</th><th>Goes to</th><th>Carries</th><th /></tr></thead>
          <tbody>
            {patch.outputs.map((o, i) => {
              const ok = patch.confirmed?.some((c) => c.out === o.out && c.source === o.source);
              return (
                <tr key={i}>
                  <td><NumField bare label={"Output number " + (i + 1)} value={o.out} min={1} max={devOut ?? 64} onCommit={(v) => setOut(i, { out: v })} /></td>
                  <td><label className="chk"><input type="checkbox" aria-label={"Stereo output " + o.out} checked={o.stereo} onChange={(e) => setOut(i, { stereo: e.target.checked })} /> {o.stereo ? "with " + (o.out + 1) : ""}</label></td>
                  <td><select aria-label={"Kind of output " + o.out} value={o.kind} onChange={(e) => setKind(i, e.target.value as PatchOutput["kind"])}>
                    <option value="house">The house (the room)</option><option value="monitor">A wired monitor</option><option value="listen">Your headphones (Listen)</option></select>
                    {listenWhy[i] && <p className="why" role="status">{listenWhy[i]}</p>}</td>
                  <td><select aria-label={"Source of output " + o.out} value={o.source} onChange={(e) => setOut(i, { source: e.target.value })}>
                    {[...new Set([o.source, ...sourcesFor(o.kind)])].map((s) => <option key={s} value={s}>{label(s)}</option>)}</select>
                    {ok && <span className="pill warn">confirmed for the house</span>}{missing(o) && <span className="pill bad">not on this device</span>}</td>
                  <td><button className="icob" aria-label={"Remove output " + o.out} onClick={() => void apply(patch.outputs.filter((_, j) => j !== i))}><Icon n="trash" /></button></td>
                </tr>
              );
            })}
          </tbody>
        </table>
        <div className="row">
          <button onClick={addOutput}><Icon n="plus" />Add output</button>
          {devOut !== null && devOut >= 2 && devOut < 10 && <button onClick={houseMix}>Stereo house mix to outputs 1-2</button>}
          <span className="grow" />
          <label className="fld">House delay <NumField bare label="House delay" unit="ms" value={patch.house_delay_ms} min={0} max={100} onCommit={(v) => void cmd(() => api.setHouseDelay(v))} /></label>
        </div>
        {patch.outputs.length === 0 && <p className="empty">No outputs are patched, so nothing leaves the PC. Add one.</p>}
        {!patch.outputs.some((o) => o.kind === "listen") && <p className="note">No output is set to your headphones (Listen), so Solo on the Mix page cannot be heard.</p>}
      </section>
      {confirm && (
        <Dialog label="Confirm house output" title="Send this to the house?" danger onCancel={() => setConfirm(null)}>
            <p>{confirm.message}</p>
            <ul>{confirm.outputs.map((o) => <li key={o.out}>Output {o.out}: {label(o.source)}</li>)}</ul>
            <p className="sub">The congregation will hear it. Nothing changes until you confirm.</p>
            <div className="row">
              <button className="danger" onClick={() => void cmd(() => api.confirmRouting(confirm.token)).then(() => setConfirm(null))}>Confirm and apply</button>
              <button onClick={() => setConfirm(null)}>Cancel</button>
            </div>
        </Dialog>
      )}
      <MidiSection />
    </Page>
  );
}

/** what a pedal may do, in the desk's words (MIDI.md 2, CORE-API 5.2); an id keeps a row's choice in the select */
const DOES: { id: string; words: string; action: string; args: Record<string, unknown> }[] = [
  { id: "play_or_stop_bar", words: "Play or stop at the bar", action: "transport.play_or_stop", args: { when: "bar" } },
  { id: "play_or_stop_now", words: "Play or stop now", action: "transport.play_or_stop", args: { when: "now" } },
  { id: "stop_bar", words: "Stop at the bar", action: "transport.stop", args: { when: "bar" } },
  { id: "stop_now", words: "Stop now", action: "transport.stop", args: { when: "now" } },
  { id: "fade_out", words: "Fade tracks out", action: "transport.stop", args: { when: "fade" } },
  { id: "unfade", words: "Bring tracks back", action: "transport.unfade", args: {} },
  { id: "next", words: "Next song", action: "setlist.next", args: {} },
  { id: "prev", words: "Previous song", action: "setlist.prev", args: {} },
  { id: "go_next", words: "Go to the next song now", action: "transport.go_next", args: {} },
  { id: "loop_current", words: "Repeat this section on/off", action: "transport.loop_current", args: {} },
  { id: "repeat_once", words: "Again once", action: "transport.repeat", args: { mode: "once" } },
  { id: "repeat_off", words: "Go on from the repeat", action: "transport.repeat", args: { mode: "off" } },
  { id: "jump_chorus", words: "Jump to the next chorus", action: "transport.jump_next_kind", args: { kind: "chorus", at: "bar" } },
  { id: "jump_verse", words: "Jump to the next verse", action: "transport.jump_next_kind", args: { kind: "verse", at: "bar" } },
  { id: "jump_bridge", words: "Jump to the next bridge", action: "transport.jump_next_kind", args: { kind: "bridge", at: "bar" } },
  { id: "pad_on", words: "Pad on", action: "pad.set", args: { on: true } },
  { id: "pad_off", words: "Pad off", action: "pad.set", args: { on: false } },
];
/** an entry's action and arguments as one string, so a row can find the words that fit it */
const doesKey = (e: { action: string; args: Record<string, unknown> }) =>
  JSON.stringify([e.action, Object.entries(e.args).sort(([a], [b]) => (a < b ? -1 : 1))]);
const doesOf = (e: { action: string; args: Record<string, unknown> }) => DOES.find((d) => doesKey(d) === doesKey(e));

/** the pedal's message in words: "Note 60 on channel 16", "Controller 20 on channel 15", "Program change on channel 1" */
const messageWords = (m: MidiMapEntry["match"]) =>
  m.type === "pc" ? "Program change on channel " + m.channel
    : (m.type === "cc" ? "Controller " : "Note ") + (m.number ?? 0) + " on channel " + m.channel;

function MidiSection() {
  const { api, state, snap } = useDesk();
  const cmd = useCmd();
  const [draft, setDraft] = useState<MidiMap | null>(null);
  const [argErr, setArgErr] = useState<number | null>(null);
  /** the row waiting for a pedal: MIDI learn runs no action and ends by itself 30 s after it began */
  const [learning, setLearning] = useState<number | null>(null);
  const map = draft ?? state.midi.map;
  const mapRef = useRef(map);
  mapRef.current = map;
  const learningRef = useRef(learning);
  learningRef.current = learning;
  const setEntry = (i: number, f: (e: MidiMapEntry) => MidiMapEntry) => setDraft({ ...map, in: map.in.map((e, j) => (j === i ? f(e) : e)) });
  const startLearn = (i: number) => { setLearning(i); void cmd(() => api.setMidiLearn(true)); };
  const endLearn = () => { setLearning(null); void cmd(() => api.setMidiLearn(false)); };
  // the last message is the one the row takes, and it ends learn (CORE-API 11, 2026-11-30 player phase 2)
  useEffect(() => {
    if (learning === null) return;
    const timer = setTimeout(endLearn, 30_000);
    const off = api.onMidiInput((m) => {
      const at = learningRef.current;
      if (at === null) return;
      setDraft((d) => {
        const base = d ?? mapRef.current;
        const match = { ...m, ...(m.type === "pc" ? { number: undefined, min_value: undefined } : { number: m.number ?? 0, min_value: m.value }) };
        return { ...base, in: base.in.map((e, j) => (j === at ? { ...e, match } : e)) };
      });
      endLearn();
    });
    return () => { clearTimeout(timer); off(); };
  });
  // leaving the page leaves learn off too, so the pedal runs its action again
  useEffect(() => () => { if (learningRef.current !== null) void api.setMidiLearn(false); }, [api]);
  const ports = snap.catalog.midiPorts;
  return (
    <section className="card" aria-label="MIDI">
      <h3>MIDI pedals and lyrics</h3>
      <p className="note">In: a foot pedal or pad can play, stop, loop and move to the next song. Out: a message at each song and section change, so lyrics and lights follow.</p>
      <div className="row end">
        <Field label="In port"><select aria-label="In port" value={state.midi.in_port ?? ""} onChange={(e) => void cmd(() => api.setMidi({ inPort: e.target.value || null }))}>
          <option value="">Off</option>{ports.in.map((p) => <option key={p} value={p}>{p}</option>)}</select></Field>
        <Field label="Out port"><select aria-label="Out port" value={state.midi.out_port ?? ""} onChange={(e) => void cmd(() => api.setMidi({ outPort: e.target.value || null }))}>
          <option value="">Off</option>{ports.out.map((p) => <option key={p} value={p}>{p}</option>)}</select></Field>
      </div>
      <h4>In: what a pedal does</h4>
      <table className="tbl midi" aria-label="MIDI input map">
        <thead><tr><th>Pedal message</th><th>Does</th><th>Learn</th></tr></thead>
        <tbody>
          {map.in.map((e, i) => {
            const does = doesOf(e);
            return (
              <tr key={i}>
                <td className="mmsg">
                  <span className="msg">{messageWords(e.match)}</span>
                  {/* a mapping with no words of its own keeps every raw field, so an edit elsewhere never loses it */}
                  {!does && (
                    <details className="mraw">
                      <summary>Show details</summary>
                      <div className="rawrow">
                        <select aria-label={"MIDI type " + (i + 1)} value={e.match.type} onChange={(x) => setEntry(i, (en) => ({ ...en, match: { ...en.match, type: x.target.value as MidiMapEntry["match"]["type"] } }))}>
                          <option value="note_on">note on</option><option value="cc">control change</option><option value="pc">program change</option></select>
                        <NumField bare label={"MIDI channel " + (i + 1)} value={e.match.channel} min={1} max={16} onCommit={(v) => setEntry(i, (en) => ({ ...en, match: { ...en.match, channel: v } }))} />
                        {e.match.type !== "pc" && <NumField bare label={"MIDI number " + (i + 1)} value={e.match.number ?? 0} min={0} max={127} onCommit={(v) => setEntry(i, (en) => ({ ...en, match: { ...en.match, number: v } }))} />}
                        {e.match.type !== "pc" && <NumField bare label={"MIDI min value " + (i + 1)} value={e.match.min_value ?? 0} min={0} max={127} onCommit={(v) => setEntry(i, (en) => ({ ...en, match: { ...en.match, min_value: v } }))} />}
                        <select aria-label={"MIDI action " + (i + 1)} value={e.action} onChange={(x) => setEntry(i, (en) => ({ ...en, action: x.target.value }))}>
                          {(ACTIONS.includes(e.action) ? ACTIONS : [e.action, ...ACTIONS]).map((a) => <option key={a} value={a}>{a}</option>)}</select>
                        <input aria-label={"MIDI args " + (i + 1)} aria-invalid={argErr === i || undefined} defaultValue={JSON.stringify(e.args)} key={JSON.stringify(e.args)}
                          onBlur={(x) => { try { const a = JSON.parse(x.target.value) as Record<string, unknown>; setArgErr(null); setEntry(i, (en) => ({ ...en, args: a })); } catch { setArgErr(i); } }} />
                      </div>
                    </details>
                  )}
                </td>
                <td>
                  <select aria-label={"MIDI does " + (i + 1)} value={does?.id ?? ""}
                    onChange={(x) => { const d = DOES.find((y) => y.id === x.target.value); if (d) setEntry(i, (en) => ({ ...en, action: d.action, args: { ...d.args } })); }}>
                    {!does && <option value="">Not one of these</option>}
                    {DOES.map((d) => <option key={d.id} value={d.id}>{d.words}</option>)}
                  </select>
                </td>
                <td className="mlearn">
                  {learning === i
                    ? <><span className="note">Press the pedal...</span><button className="sm" onClick={endLearn}>Cancel</button></>
                    : <button className="sm" disabled={learning !== null} onClick={() => startLearn(i)}>Learn</button>}
                  <button className="icob" aria-label={"Remove mapping " + (i + 1)} title="Remove this mapping" onClick={() => setDraft({ ...map, in: map.in.filter((_, j) => j !== i) })}><Icon n="trash" /></button>
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
      <h4>Out: what is sent</h4>
      <div className="row end">
        <Field label="Channel"><NumField bare label="Cue out channel" value={map.out.channel} min={1} max={16} onCommit={(v) => setDraft({ ...map, out: { ...map.out, channel: v } })} /></Field>
        <Field label="Section CC"><NumField bare label="Section CC" value={map.out.section_cc} min={0} max={127} onCommit={(v) => setDraft({ ...map, out: { ...map.out, section_cc: v } })} /></Field>
        <Field label="Kind CC"><NumField bare label="Kind CC" value={map.out.kind_cc} min={0} max={127} onCommit={(v) => setDraft({ ...map, out: { ...map.out, kind_cc: v } })} /></Field>
        <Field label="Stop CC"><NumField bare label="Stop CC" value={map.out.stop_cc} min={0} max={127} onCommit={(v) => setDraft({ ...map, out: { ...map.out, stop_cc: v } })} /></Field>
        <label className="chk tall"><input type="checkbox" checked={map.out.song_program} onChange={(e) => setDraft({ ...map, out: { ...map.out, song_program: e.target.checked } })} /> Send the song's program</label>
      </div>
      <div className="row">
        <button onClick={() => {
          const at = map.in.length;
          setDraft({ ...map, in: [...map.in, { match: { type: "note_on", channel: 16, number: 60, min_value: 1 }, action: "transport.play_or_stop", args: { when: "bar" } }] });
          startLearn(at); // Add mapping starts in learn mode
        }}>Add mapping</button>
        <button className="primary" disabled={draft === null || argErr !== null} onClick={() => void cmd(() => api.setMidi({ map: draft! })).then(() => setDraft(null))}>Save MIDI map</button>
        <button disabled={draft === null} onClick={() => { setDraft(null); setArgErr(null); }}>Undo changes</button>
      </div>
    </section>
  );
}
