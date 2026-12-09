// The tracks pane (PLAN-PLAYER section 6): what the room hears of each group of tracks, one 48 px row each - house
// level, meter, "Ears only" (tracks.set_group_mute: silent in the house, the level kept) and Solo on the PC headphones -
// with click and guide above them, one row each, which only ever go to ears, and "Listen to the house" beside the switch.
// "Stems" swaps the groups for one row per stem of the playing (else ready) song with a live level, mute and a listen
// solo, "Keep for this song" and "Undo all" (CORE-API 11, 2026-11-30 player phase 4), and the pad keeps one 48 px row
// whose words open its sound, key, level and crossfade in a small dialog.

import { useContext, useEffect, useState } from "react";
import type { StemChange } from "../core/api";
import type { EngineerState, MusicianInfo, Song } from "../core/protocol";
import { errorInfo } from "./backend";
import { Dialog, Field, LiveMeter, NoticeCtx, NumField, Slider, SoloCtx, Toggle, fmtDb, useCmd, useDesk } from "./ui";

/** the pad's twelve keys, as their WAVs are named (CORE-API 11, 2026-11-30 player phase 4) */
const PAD_KEYS = ["C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B"];
const VIEW_KEY = "wedgeless.tracksView"; // the Groups / Stems choice survives a reload
const THIN_KEY = "wedgeless.thin_tracks"; // so do the half-width strips (twice as many faders in view)
/** a level's figure in a strip: without its unit in a thin one */
const figure = (text: string, thin: boolean) => (thin ? text.replace(" dB", "") : text);

/** the click or the guide in every musician's own mix: on, off and who hears it (never the house) */
function EarSendRow({ src, name, musicians, mixes }: { src: "click" | "guide"; name: string; musicians: MusicianInfo[]; mixes: EngineerState["mixes"] }) {
  const { api } = useDesk();
  const cmd = useCmd();
  const sends = musicians.map((m) => mixes[m.id]?.sends[src]);
  const on = sends.filter((s) => s && !s.mute).length;
  const none = musicians.length === 0;
  const mute = (muted: boolean) => { for (const m of musicians) void cmd(() => api.setMixMute(m.id, src, muted)); };
  return (
    <div className={"trow ear" + (!none && on === 0 ? " alloff" : "")} role="group" aria-label={name + " for everyone"}>
      <b>{name}</b>
      <span className="tag">ears only</span>
      {/* how many ears have it, as a column of lamps: one for each musician */}
      <span className="lamps" aria-hidden="true">{sends.map((s, i) => <i key={i} className={s && !s.mute ? "on" : ""} title={musicians[i]!.name} />)}</span>
      <em>{none ? "Add musicians first" : on + " of " + musicians.length + " on"}</em>
      <span className="pairs">
        <button className="sm" aria-label="On for everyone" disabled={none} onClick={() => mute(false)}>On</button>
        <button className="sm" aria-label="Off for everyone" disabled={none} onClick={() => mute(true)}>Off</button>
      </span>
    </div>
  );
}

/** one stem: its level (-40 is off), a meter, Mute and a Solo that only the PC headphones hear; "fixed" when the
 * engine says out_of_range (a stem past the 64th channel keeps its saved level) */
function StemRow(props: {
  stem: Song["stems"][number]; live: { db: number | null; mute: boolean } | undefined; fixed: boolean;
  onLevel: (db: number | null) => void; onMute: (on: boolean) => void; thin: boolean;
}) {
  const { stem, live, thin } = props;
  const solo = useContext(SoloCtx);
  const saved = stem.default_db ?? -40; // off (null) is the bottom of the fader, for the saved level and the live one
  const db = live ? live.db ?? -40 : saved; // an off stem shows off, not the level the song was saved with
  const mute = live?.mute ?? (stem.mute ?? false);
  const differs = !!live && (db !== saved || mute !== (stem.mute ?? false));
  return (
    <div className={"strow" + (mute ? " muted" : "") + (solo.isSolo("stem:" + stem.id, null) ? " soloed" : "")} role="group" aria-label={stem.name}>
      <b title={stem.name}>{stem.name}{differs && <i className="dot" role="img" aria-label="Changed for now" title="Changed for now" />}</b>
      {props.fixed ? <span className="fixd" title="This stem keeps its saved level">fixed</span> : (
        <Slider vertical label={stem.name + " level"} value={db} min={-40} max={10} step={1} mark={0} text={fmtDb(db <= -40 ? null : db)} disabled={mute} meter={(m) => m.stems?.[stem.id] ?? null}
          onReset={() => props.onLevel(0)} onChange={(v) => props.onLevel(v <= -40 ? null : v)} />
      )}
      {props.fixed && <LiveMeter pick={(m) => m.stems?.[stem.id] ?? null} flat />}
      <em>{figure(fmtDb(db <= -40 ? null : db), thin)}</em>
      {!props.fixed && (
        <>
          <button className="sm mute-btn" aria-pressed={mute} aria-label={"Mute " + stem.name} onClick={() => props.onMute(!mute)}>{thin ? "M" : "Mute"}</button>
          <button className="sm solo-btn" aria-pressed={solo.isSolo("stem:" + stem.id, null)} aria-label={"Solo " + stem.name}
            title="Hear this stem on the PC headphones only" onClick={() => solo.toggle("stem:" + stem.id, null)}>{thin ? "S" : "Solo"}</button>
        </>
      )}
    </div>
  );
}

/** the pad at the end of the pane: on or off, its sound, its key, its level, why it is silent, and its fade in Details */
export function PadPanel() {
  const { api, state } = useDesk();
  const cmd = useCmd();
  const [open, setOpen] = useState(false);
  const pad = state.pad;
  if (!pad) return null;
  const pads = state.pads ?? [];
  // the words on the row: which sound, and the key that sounds now
  const words = pads.length === 0 ? "No pad sounds" : pad.pad_id ? pad.pad_id + (pad.now_key ? " - in " + pad.now_key : "") : "No sound chosen";
  return (
    <>
      <div className={"padrow" + (pad.on ? " on" : "")} role="group" aria-label="Pad">
        <b>Pad</b>
        {/* the key that sounds, as a figure (said in words on the button beside it) */}
        <i className="padkey" aria-hidden="true" data-word={pad.now_key ?? (pad.key === "follow" ? "-" : pad.key)} />
        <Toggle on={pad.on} label={pad.on ? "On" : "Off"} aria="Pad on or off" onChange={(on) => void cmd(() => api.setPad({ on }))} />
        <button className="sm padstate" aria-haspopup="dialog" aria-expanded={open} onClick={() => setOpen(true)}>{words}</button>
      </div>
      {open && (
        <Dialog label="Pad details" title="Pad" onCancel={() => setOpen(false)}>
          {pads.length === 0
            ? <p className="note">{"No pad sounds. Put a folder of WAV keys in " + state.library_path + "/pads (scripts/make-pads.py makes one on this PC for your own use)."}</p>
            : <>
              <Field label="Sound">
                <select aria-label="Pad sound" value={pad.pad_id ?? ""} onChange={(e) => void cmd(() => api.setPad({ padId: e.target.value }))}>
                  {pads.map((p) => <option key={p.id} value={p.id}>{p.id}</option>)}
                </select>
              </Field>
              <Field label="Key">
                <select aria-label="Pad key" value={pad.key} onChange={(e) => void cmd(() => api.setPad({ key: e.target.value }))}>
                  <option value="follow">Follows the song</option>
                  {PAD_KEYS.map((k) => <option key={k} value={k}>{k}</option>)}
                </select>
              </Field>
              {/* the same choice as twelve keys to press: one press in the gap between two songs */}
              <div className="padkeys" role="group" aria-label="Pad key, one press">
                <button className="wide" aria-pressed={pad.key === "follow"} aria-label="Key follows the song" onClick={() => void cmd(() => api.setPad({ key: "follow" }))}>Follow</button>
                {PAD_KEYS.map((k) => <button key={k} aria-pressed={pad.key === k} aria-label={"Key " + k} onClick={() => void cmd(() => api.setPad({ key: k }))}>{k}</button>)}
              </div>
              <span className="fld grow">Level
                <Slider label="Pad level" value={pad.db ?? -12} min={-40} max={0} step={1} text={fmtDb(pad.db)}
                  onReset={() => void cmd(() => api.setPad({ db: -12 }))} onChange={(v) => void cmd(() => api.setPad({ db: v }))} />
                <em>{fmtDb(pad.db)}</em>
              </span>
              {pad.now_key && <p className="note">Sounds in {pad.now_key}</p>}
            </>}
          {pad.problem && <p className="note" role="status">{pad.problem}</p>}
          <span className="fld">Crossfade
            <NumField bare label="Pad fade" value={pad.fade_ms / 1000} min={0.5} max={15} step={0.5} unit="s"
              onCommit={(v) => void cmd(() => api.setPad({ fadeMs: Math.round(v * 1000) }))} />
          </span>
          <div className="row"><button onClick={() => setOpen(false)}>Close</button></div>
        </Dialog>
      )}
    </>
  );
}

export function TracksPane() {
  const { api, state, snap } = useDesk();
  const cmd = useCmd();
  const post = useContext(NoticeCtx);
  const solo = useContext(SoloCtx);
  const [view, setView] = useState<"groups" | "stems">(() => (localStorage.getItem(VIEW_KEY) === "stems" ? "stems" : "groups"));
  const pick = (v: "groups" | "stems") => { setView(v); localStorage.setItem(VIEW_KEY, v); };
  const [thin, setThin] = useState(() => localStorage.getItem(THIN_KEY) === "1");
  const toggleThin = () => { setThin(!thin); localStorage.setItem(THIN_KEY, thin ? "0" : "1"); };
  const t = state.transport;
  const songId = t.song_id ?? state.setlist.items[state.setlist.index ?? -1]?.song_id ?? null;
  const [song, setSong] = useState<Song | null>(null);
  const [fixed, setFixed] = useState<string[]>([]);
  const [nonce, setNonce] = useState(0);
  // the stems come from the song's own document, which the catalog does not carry: read once per song (and after a keep)
  useEffect(() => {
    if (view !== "stems" || !songId) { setSong(null); return; }
    let live = true;
    void cmd(() => api.getSong(songId)).then((s) => { if (live && s) setSong(s); });
    return () => { live = false; };
  }, [view, songId, nonce, api, cmd]);
  useEffect(() => { setFixed([]); }, [songId]);
  const levels = (songId ? state.stem_levels?.[songId] : undefined) ?? {};
  const order = (g: string | null) => {
    const i = snap.catalog.library.groups.findIndex((x) => x.id === g);
    return i < 0 ? 99 : i;
  };
  // click and guide keep their own rows above, so the stems list is the rest, in the library's group order
  const stems = (song?.stems ?? []).filter((s) => s.role !== "click" && s.role !== "guide").sort((a, b) => order(a.group) - order(b.group));
  const changed = stems.some((s) => levels[s.id] && (levels[s.id]!.db !== s.default_db || levels[s.id]!.mute !== (s.mute ?? false)));
  // a level the engine refuses because the stem is past its 64 settable channels stays where it is and says "fixed"
  const send = (stemId: string, change: StemChange) => {
    if (!songId) return;
    api.setStem(songId, stemId, change).then(() => post(null), (e: unknown) => {
      const i = errorInfo(e);
      if (i.code === "out_of_range") setFixed((f) => [...f, stemId]);
      else post({ code: i.code, message: i.message });
    });
  };
  const keep = (on: boolean) => {
    if (!songId) return;
    void cmd(async () => { await (on ? api.keepStems(songId) : api.resetStems(songId)); return true; }).then((ok) => { if (ok) setNonce((n) => n + 1); });
  };
  return (
    <section className={"pane p-tracks" + (thin ? " thin" : "")} aria-label="Ears and house">
      <div className="trackshead">
        <h3>{view === "groups" ? "House levels" : "Stems of this song"}</h3>
        <div className="vswitch" role="group" aria-label="Tracks view">
          <button aria-pressed={view === "groups"} onClick={() => pick("groups")}>Groups</button>
          <button aria-pressed={view === "stems"} onClick={() => pick("stems")}>Stems</button>
        </div>
        <button className="sm thintg" aria-pressed={thin} title="Half-width strips: twice as many faders in view" onClick={toggleThin}>Thin strips</button>
        <button className="solo-btn" aria-pressed={solo.isSolo("house", null)} title="Hear the house mix on the PC headphones only"
          onClick={() => solo.toggle("house", null)}>Listen to the house</button>
      </div>
      <div className="erows">
        <EarSendRow src="click" name="Click" musicians={state.musicians} mixes={state.mixes} />
        <EarSendRow src="guide" name="Guide" musicians={state.musicians} mixes={state.mixes} />
      </div>
      {view === "groups" ? (
        <div className="groups">
          {snap.catalog.library.groups.map((g) => {
            const v = state.group_levels[g.id] ?? null;
            const earsOnly = state.group_mutes?.[g.id] ?? false;
            return (
              <div key={g.id} className={"trow" + (earsOnly ? " earsonly" : "") + (solo.isSolo("grp:" + g.id, null) ? " soloed" : "")}>
                <b title={g.name}>{g.name}</b>
                <Slider vertical label={g.name + " house level"} value={v ?? -40} min={-40} max={6} step={1} mark={0} text={fmtDb(v)} meter={(ms) => ms.groups[g.id] ?? null}
                  className={earsOnly ? "quiet" : ""} onReset={() => void cmd(() => api.setGroupLevel(g.id, 0))}
                  onChange={(x) => void cmd(() => api.setGroupLevel(g.id, x <= -40 ? null : x))} />
                <em>{v === null ? "Off" : figure((v > 0 ? "+" : "") + v + " dB", thin)}</em>
                <button className="sm ears-btn" aria-pressed={earsOnly} aria-label={g.name + " ears only"}
                  title={earsOnly ? "Back in the house at its own level" : "Silent in the house; the ears still hear it"}
                  onClick={() => void cmd(() => api.setGroupMute(g.id, !earsOnly))}>{thin ? "E" : "Ears"}</button>
                <button className="sm solo-btn" aria-pressed={solo.isSolo("grp:" + g.id, null)} aria-label={"Solo " + g.name}
                  title="Hear this group on the PC headphones only" onClick={() => solo.toggle("grp:" + g.id, null)}>{thin ? "S" : "Solo"}</button>
              </div>
            );
          })}
        </div>
      ) : (
        <>
          <div className="stems">
            {!song && <p className="note">{songId ? "Loading the stems..." : "No song is loaded."}</p>}
            {stems.map((s) => (
              <StemRow key={s.id} stem={s} live={levels[s.id]} fixed={fixed.includes(s.id)} thin={thin}
                onLevel={(db) => send(s.id, { db })} onMute={(mute) => send(s.id, { mute })} />
            ))}
          </div>
          {changed && <div className="changed"><span>Changed for now</span>
            <button className="sm" onClick={() => keep(true)}>Keep for this song</button>
            <button className="sm" onClick={() => keep(false)}>Undo all</button>
          </div>}
        </>
      )}
    </section>
  );
}
