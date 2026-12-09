// The setlist pane (PLAN-PLAYER section 6): the songs of the loaded setlist, what each waits for, and a press that makes
// one next; "Plan" turns the pane into the setlists and their editor in the same width, and "Back to live" returns.
// The show's own settings (the fade length, the spoken cues) sit in its header, beside Plan.

import { useEffect, useState } from "react";
import type { CueSettings, Setlist, SetlistItem } from "../core/protocol";
import { errorInfo } from "./backend";
import { findImportSongs, importAndSave, ImportProgressView, useImportProgress } from "./Library";
import type { FoundSong } from "./Library";
import { Dialog, Field, Icon, NumField, Toggle, fmtLen, useCmd, useDesk } from "./ui";

const slug = (s: string) => s.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");

/** the five transitions a setlist item may have, in words (CORE-API 11, 2026-11-30 player phase 3) */
const TRANSITIONS: [SetlistItem["transition"], string][] = [
  ["stop", "Then wait for Play"],
  ["auto_next", "Then play the next song"],
  ["crossfade", "Crossfade into the next song"],
  ["overlap", "Overlap with the next song"],
  ["click_on", "Then keep the click going"],
];
/** a crossfade and an overlap take a length and may end early, at a section */
const timed = (tr: SetlistItem["transition"]) => tr === "crossfade" || tr === "overlap";
const secs = (ms: number | undefined) => String((ms ?? 5000) / 1000);

/** what a row's gear does after this song, in the live pane's one chip: "Crossfades 5 s" */
function transitionWord(it: SetlistItem): string {
  return it.transition === "auto_next" ? "Plays on"
    : it.transition === "crossfade" ? "Crossfades " + secs(it.transition_ms) + " s"
    : it.transition === "overlap" ? "Overlaps " + secs(it.transition_ms) + " s"
    : it.transition === "click_on" ? "Click goes on"
    : "Waits";
}

/** the second line of a row: the key and tempo a song has, never an empty key or a guessed 120 bpm */
function keyTempo(song: { key: string | null; bpm: number; sections: unknown[] } | undefined): string {
  if (!song) return "";
  return [song.key ? "Key " + song.key : "", !(song.sections.length === 0 && song.bpm === 120) ? song.bpm + " bpm" : ""]
    .filter(Boolean).join(" - ");
}

export function SetlistPane() {
  const { api, state, snap } = useDesk();
  const cmd = useCmd();
  const [plan, setPlan] = useState(false);
  const [settings, setSettings] = useState(false);
  const t = state.transport;
  // the spoken cues are the show's, saved (CORE-API 11, 2026-11-30 player phase 5)
  const cues: CueSettings = state.player?.cues ?? { on: false, pack: "words", db: -6 };
  // the packs the library's cues folder offers: the select's options (CORE-API 11, 2026-11-30 player phase 5)
  const packs = state.cue_packs ?? [];
  const setCues = (patch: Partial<CueSettings>) => void cmd(() => api.setPlayerCues({ ...cues, ...patch }));
  const playing = t.state !== "stopped";
  const items = state.setlist.items;
  const loadedName = snap.catalog.setlists.find((l) => l.id === state.setlist.id)?.name;
  const songOf = (id: string) => snap.catalog.songs.find((s) => s.id === id);
  // the row after the one playing, or the one a queued next / go_next names (phase 2 and 3)
  const queued = t.queue.find((e) => e.type === "next_item" || e.type === "go_next");
  const nextIndex = queued && "item_id" in queued ? items.findIndex((it) => it.id === queued.item_id)
    : playing && t.state !== "click" && t.index !== null ? t.index + 1 : -1;
  return (
    <div className="pane p-setlist">
      <section aria-label="Setlist now" hidden={plan}>
        <div className="panehead">
          <h3 title={loadedName ? "Setlist now: " + loadedName : "Setlist now"}>Setlist now{loadedName && <small className="setname">{loadedName}</small>}</h3>
          <span className="phbtns">
            <button className="sm" onClick={() => setSettings(true)}>Player settings</button>
            <button className="sm" onClick={() => setPlan(true)}>Plan</button>
          </span>
        </div>
        {/* a table in looks, a list for a reader: number, title, key, tempo, length, and what happens after the song */}
        {items.length > 0 && <div className="ithead" aria-hidden="true"><span>#</span><span>Song</span><span>Key</span><span>BPM</span><span>Length</span><span>Then</span></div>}
        <ol className="items">
          {items.map((it, i) => {
            const now = playing && t.index === i;
            const cur = !now && state.setlist.index === i;
            const next = i === nextIndex && i !== t.index;
            const song = songOf(it.song_id);
            const title = song?.title ?? it.song_id;
            // a song the service has left behind: above the one that plays, or above the ready one
            const at = playing && t.index !== null ? t.index : state.setlist.index;
            const done = at !== null && i < at;
            const facts = keyTempo(song);
            const tempo = song && !(song.sections.length === 0 && song.bpm === 120) ? String(song.bpm) : "";
            return (
              <li key={it.id ?? i} className={[now || cur ? "now" : "", now ? "playing" : "", next ? "nextone" : "", done ? "done" : ""].filter(Boolean).join(" ")}>
                <span className="idx">{now ? <Icon n="live" /> : i + 1}</span>
                <div className="ititle">
                  {/* by its id when it has one: a setlist saved on another screen may have moved the row (CORE-API 11) */}
                  <button title={title} disabled={!state.setlist.id} onClick={() => state.setlist.id && void cmd(() => (it.id ? api.selectSetlistItemById(state.setlist.id!, it.id) : api.selectSetlistItem(state.setlist.id!, i)))}>
                    <span>{title}</span>
                  </button>
                  <small>{facts}</small>
                </div>
                <span className="icell ikey" aria-hidden="true" data-word={song?.key ?? ""} />
                <span className="icell" aria-hidden="true" data-word={tempo} />
                <span className="icell" aria-hidden="true" data-word={song ? fmtLen(song.length_samples) : ""} />
                <span className="istat">
                  {now && <span className="pill ok">Now</span>}
                  {cur && !playing && <span className="pill off">Ready</span>}
                  {next && <span className="pill next">Next</span>}
                  <span className={"tag " + (it.transition !== "stop" ? "on" : "")} title="What happens after this song"><Icon n={"tr-" + it.transition} />{transitionWord(it)}</span>
                </span>
                {next && <span className="goline"><button className="sm gonext" disabled={!!t.transition} aria-label={"Go to " + title + " now"} title={"Go to " + title + " now"} onClick={() => void cmd(() => api.goNext())}>Go now</button></span>}
              </li>
            );
          })}
          {items.length === 0 && <li className="empty"><span>No setlist loaded.</span><button className="sm" onClick={() => setPlan(true)}>Choose a setlist</button></li>}
        </ol>
        {settings && (
          <Dialog label="Player settings" title="Player settings" onCancel={() => setSettings(false)}>
            <p className="note">How long "Fade tracks out" takes, on this desk and on the leader's phone.</p>
            <span className="fld">Fade length
              <NumField bare label="Fade length" value={(state.player?.fade_ms ?? 3000) / 1000} min={1} max={15} unit="s"
                onCommit={(v) => void cmd(() => api.setPlayerFade(Math.round(v * 1000)))} />
            </span>
            <h4>Spoken cues</h4>
            <p className="note">When you jump, the band hears the section's name and the count. Ears only.</p>
            <div className="row">
              <Toggle on={cues.on} label="Spoken cues" onChange={(on) => setCues({ on })} />
              {packs.length > 0 && (
                <Field label="Pack">
                  <select aria-label="Cue pack" value={cues.pack} onChange={(e) => setCues({ pack: e.target.value })}>
                    {/* the saved pack stays listed, marked, while its folder is gone (CORE-API 11, 2026-11-30 player phase 5) */}
                    {cues.pack !== "" && !packs.includes(cues.pack) && <option value={cues.pack}>{cues.pack} (not found)</option>}
                    {packs.map((p) => <option key={p} value={p}>{p}</option>)}
                  </select>
                </Field>
              )}
              <Field label="Level">
                <NumField bare label="Cue level" value={cues.db ?? -6} min={-60} max={0} unit="dB" onCommit={(v) => setCues({ db: v })} />
              </Field>
            </div>
            {packs.length === 0
              ? <p className="note">{"No cue packs. Put a folder of WAV words in " + state.library_path + "/cues (scripts/make-cues.py makes one with this PC's voice for your own use)."}</p>
              : <p className="note">A pack is one folder of spoken words in the library's cues folder.</p>}
            <div className="row"><button onClick={() => setSettings(false)}>Close</button></div>
          </Dialog>
        )}
      </section>
      <section aria-label="Setlists" hidden={!plan}>
        <SetlistEditor onBack={() => setPlan(false)} />
      </section>
    </div>
  );
}

/** "Add song": the songs in the library, and the songs in the import folders (imported and saved when picked) */
function SongPicker({ onAdd, onClose }: { onAdd: (id: string) => void; onClose: () => void }) {
  const { api, snap } = useDesk();
  const [songs, setSongs] = useState<FoundSong[] | null>(null);
  const [lookErr, setLookErr] = useState<string | null>(null);
  const [job, setJob] = useState<FoundSong | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [q, setQ] = useState("");
  const progress = useImportProgress();
  useEffect(() => { findImportSongs(api).then(setSongs, (e: unknown) => setLookErr(errorInfo(e).message)); }, [api]);
  const addFound = async (s: FoundSong) => {
    setProblem(null);
    setJob(s);
    const r = await importAndSave(api, s.path);
    setJob(null);
    if (r.ok) {
      setSongs((cur) => cur && cur.map((x) => (x.path === s.path ? { ...x, song_id: r.id } : x)));
      onAdd(r.id);
    } else {
      setProblem(r.code === "needs_review"
        ? s.name + " was not added: some of its stems have no role. Open it in the Library to give every stem a role, then add it here."
        : s.name + " was not added: " + r.message);
    }
  };
  const fromFolders = (songs ?? []).filter((s) => s.song_id === null);
  // the search box filters both lists: a word from the title of a song, or from the name of a folder entry
  const word = q.trim().toLowerCase();
  const finds = (text: string) => text.toLowerCase().includes(word);
  const libShown = snap.catalog.songs.filter((s) => finds(s.title));
  const foldersShown = fromFolders.filter((s) => finds(s.name));
  const wanted = '"' + q.trim() + '"';
  return (
    <section className="picker" aria-label="Add a song">
      <div className="row between"><h4>Add a song</h4><button className="sm" disabled={job !== null} onClick={onClose}>Close</button></div>
      <label className="fld search">Search songs
        <input value={q} placeholder="A word from the title" onChange={(e) => setQ(e.target.value)} />
      </label>
      {problem && <p className="banner bad" role="alert"><Icon n="warn" /><span>{problem}</span></p>}
      {job && <ImportProgressView path={job.path} p={progress} />}
      <h5>In the library</h5>
      <ul className="plist">
        {libShown.map((s) => <li key={s.id}><span>{s.title}</span><button disabled={job !== null} aria-label={"Add " + s.title} onClick={() => onAdd(s.id)}>Add</button></li>)}
        {libShown.length === 0 && <li className="empty">{word ? "No song in the library matches " + wanted + "." : "No songs in the library yet."}</li>}
      </ul>
      <h5>In your import folders</h5>
      <ul className="plist">
        {foldersShown.map((s) => <li key={s.path}><span>{s.name}<small>{s.path}</small></span><button disabled={job !== null} aria-label={"Add " + s.name} onClick={() => void addFound(s)}>Import and add</button></li>)}
        {songs === null && !lookErr && <li className="empty">Looking in your import folders...</li>}
        {songs !== null && foldersShown.length === 0 && <li className="empty">{word ? "Nothing in your import folders matches " + wanted + "." : "Nothing new in your import folders."}</li>}
        {lookErr && <li className="empty" role="alert">Could not look in the import folders: {lookErr}</li>}
      </ul>
    </section>
  );
}

function SetlistEditor({ onBack }: { onBack: () => void }) {
  const { api, snap, state } = useDesk();
  const cmd = useCmd();
  const lists = snap.catalog.setlists;
  const songs = snap.catalog.songs;
  const [draft, setDraft] = useState<Setlist | null>(null);
  // the draft as it was opened, to tell when the editor holds changes that Close would throw away
  const [opened, setOpened] = useState<string | null>(null);
  const [picking, setPicking] = useState(false);
  const [asking, setAsking] = useState(false);
  const [deleting, setDeleting] = useState(false);
  // a new draft (or none) starts with the song picker and the questions closed
  const startDraft = (d: Setlist | null) => { setPicking(false); setAsking(false); setDeleting(false); setOpened(d ? JSON.stringify(d) : null); setDraft(d); };
  const edit = (f: (d: Setlist) => Setlist) => setDraft((d) => (d ? f(d) : d));
  const setItem = (i: number, patch: Partial<SetlistItem>) => edit((d) => ({ ...d, items: d.items.map((it, j) => (j === i ? { ...it, ...patch } : it)) }));
  // a row dragged by its handle lands where it is dropped; the arrows beside it do the same one step at a time
  const [dragging, setDragging] = useState<number | null>(null);
  const [over, setOver] = useState<number | null>(null);
  const moveTo = (from: number, to: number) => edit((d) => {
    if (from === to || from < 0 || to < 0 || from >= d.items.length || to >= d.items.length) return d;
    const items = [...d.items];
    const [it] = items.splice(from, 1);
    items.splice(to, 0, it!);
    return { ...d, items };
  });
  const move = (i: number, by: -1 | 1) => edit((d) => {
    const items = [...d.items];
    const j = i + by;
    if (j < 0 || j >= items.length) return d;
    [items[i], items[j]] = [items[j]!, items[i]!];
    return { ...d, items };
  });
  // a new transition value, or an arrangement on a row, makes the list a schema 2 file (CORE-API 11, 2026-11-30 phases 3, 5)
  const withSchema = (d: Setlist): Setlist => ({
    ...d,
    // an item that plays an arrangement ends where the arrangement ends: end_section is not allowed with one
    items: d.items.map((it) => (it.arrangement_id ? { ...it, end_section: null } : it)),
    schema: d.items.some((it) => (it.transition !== "stop" && it.transition !== "auto_next") || it.arrangement_id) ? 2 : d.schema,
  });
  /** the arrangements of a row's song (player phase 5) */
  const arrangementsOf = (songId: string) => songs.find((s) => s.id === songId)?.arrangements ?? [];
  // the engine keeps now and next by item id, so the loaded setlist may be saved while a song plays (CORE-API 11)
  const save = async () => {
    if (!draft) return;
    const ok = await cmd(async () => { await api.saveSetlist(withSchema(draft)); return true; });
    if (ok) startDraft(null);
  };
  const open = async (id: string) => {
    const l = await cmd(() => api.getSetlist(id));
    if (l) startDraft(structuredClone(l));
  };
  const isSaved = !!draft && lists.some((l) => l.id === draft.id);
  const changed = !!draft && opened !== null && JSON.stringify(draft) !== opened;
  const close = () => { if (changed) setAsking(true); else startDraft(null); };
  const addSong = (id: string) => edit((d) => ({ ...d, items: [...d.items, { song_id: id, count_in_bars: 1, start_section: null, transition: "stop", notes: "" }] }));
  // a copy of a setlist as it is saved now, under a name and an id of its own (the id a new setlist gets, kept unique)
  const duplicate = async (l: { id: string; name: string }) => {
    const full = await cmd(() => api.getSetlist(l.id));
    if (!full) return;
    const name = l.name + " copy";
    const base = slug(name);
    const taken = new Set(lists.map((x) => x.id));
    let id = base;
    for (let n = 2; taken.has(id); n++) id = base + "-" + n;
    await cmd(() => api.saveSetlist({ ...structuredClone(full), id, name }));
  };
  const remove = async (id: string) => {
    setDeleting(false);
    const ok = await cmd(async () => { await api.deleteSetlist(id); return true; });
    if (ok) startDraft(null);
  };
  return (
    <>
      <div className="panehead"><h3>Setlists</h3>
        <span className="phbtns">
          <button className="primary sm" onClick={() => startDraft({ schema: 1, id: "", name: "", items: [] })}><Icon n="plus" />New setlist</button>
          <button className="sm" onClick={onBack}>Back to live</button>
        </span>
      </div>
      {lists.length === 0 && !draft && <p className="note">No setlist yet. A setlist is the order of songs for one service; Play starts its first song.</p>}
      <ul className="lists">
        {lists.map((l) => {
          const on = state.setlist.id === l.id;
          return (
            <li key={l.id} className={on ? "now" : ""}>
              <button className="lname" title="Open this setlist to edit it" onClick={() => void open(l.id)}>{l.name}</button>
              {on ? <span className="pill ok">Loaded</span> : null}
              <button aria-label={"Load " + l.name} className={on ? "on" : ""} aria-pressed={on} onClick={() => void cmd(() => api.selectSetlistItem(l.id, 0))}>{on ? "Back to song 1" : "Load"}</button>
              <button aria-label={"Duplicate " + l.name} title="Save a copy with the same songs" onClick={() => void duplicate(l)}>Duplicate</button>
            </li>
          );
        })}
      </ul>
      {draft && (
        <div className="editor">
          <div className="row"><h4>{isSaved ? "Edit setlist" : "New setlist"}</h4>{changed && <span className="pill warn">Unsaved changes</span>}</div>
          <label className="fld sname">Name <input value={draft.name} placeholder="Sunday Set A" onChange={(e) => edit((d) => ({ ...d, name: e.target.value, id: lists.some((l) => l.id === d.id) ? d.id : slug(e.target.value) }))} /></label>
          <ol className="items edit">
            {draft.items.map((it, i) => (
              <li key={i} className={(dragging === i ? "dragging" : "") + (over === i && dragging !== null && dragging !== i ? " dropat" : "")}
                onDragOver={(e) => { if (dragging !== null) { e.preventDefault(); setOver(i); } }}
                onDrop={(e) => { e.preventDefault(); if (dragging !== null) moveTo(dragging, i); setDragging(null); setOver(null); }}>
                <span className="idx">{i + 1}</span>
                <span className="grip" draggable title={"Drag song " + (i + 1) + " to another place"} aria-hidden="true"
                  onDragStart={(e) => { setDragging(i); e.dataTransfer.effectAllowed = "move"; e.dataTransfer.setData("text/plain", String(i)); }}
                  onDragEnd={() => { setDragging(null); setOver(null); }}><Icon n="drag" /></span>
                <select aria-label={"Song " + (i + 1)} value={it.song_id} onChange={(e) => setItem(i, { song_id: e.target.value, start_section: null, arrangement_id: null })}>
                  {songs.map((s) => <option key={s.id} value={s.id}>{s.title}</option>)}
                </select>
                <select className="plays" aria-label={"Plays " + (i + 1)} value={it.arrangement_id ?? ""} onChange={(e) => {
                  const id = e.target.value || null;
                  const keeps = arrangementsOf(it.song_id).find((a) => a.id === id)?.blocks.some((b) => b.section_id === it.start_section) ?? false;
                  setItem(i, { arrangement_id: id, start_section: keeps ? it.start_section : null, end_section: null });
                }}>
                  <option value="">As recorded</option>
                  {arrangementsOf(it.song_id).map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}
                </select>
                <select aria-label={"Count-in " + (i + 1)} value={it.count_in_bars} onChange={(e) => setItem(i, { count_in_bars: Number(e.target.value) as 0 | 1 | 2 })}>
                  <option value={0}>No count-in</option><option value={1}>1 bar count-in</option><option value={2}>2 bars count-in</option></select>
                <select aria-label={"Start section " + (i + 1)} value={it.start_section ?? ""} onChange={(e) => setItem(i, { start_section: e.target.value || null })}>
                  <option value="">From the start</option>
                  {(songs.find((s) => s.id === it.song_id)?.sections ?? [])
                    .filter((s) => !it.arrangement_id || (arrangementsOf(it.song_id).find((a) => a.id === it.arrangement_id)?.blocks ?? []).some((b) => b.section_id === s.id))
                    .map((s) => <option key={s.id} value={s.id}>From {s.label}</option>)}
                </select>
                <select className="tran" aria-label={"Transition " + (i + 1)} value={it.transition} onChange={(e) => setItem(i, { transition: e.target.value as SetlistItem["transition"] })}>
                  {TRANSITIONS.map(([id, word]) => <option key={id} value={id}>{word}</option>)}</select>
                {timed(it.transition) && (
                  <span className="trx">
                    <span className="fld tlen">Length<NumField bare label={"Transition length " + (i + 1)} value={(it.transition_ms ?? 5000) / 1000} min={0.5} max={15} step={0.5} unit="s"
                      onCommit={(v) => setItem(i, { transition_ms: Math.round(v * 1000) })} /></span>
                    {!it.arrangement_id && <label className="fld tends">Ends after
                      <select aria-label={"Ends after " + (i + 1)} value={it.end_section ?? ""} onChange={(e) => setItem(i, { end_section: e.target.value || null })}>
                        <option value="">The whole song</option>
                        {(songs.find((s) => s.id === it.song_id)?.sections ?? []).map((s) => <option key={s.id} value={s.id}>{s.label}</option>)}
                      </select>
                    </label>}
                  </span>
                )}
                <input aria-label={"Notes " + (i + 1)} placeholder="Notes" value={it.notes} onChange={(e) => setItem(i, { notes: e.target.value })} />
                <span className="mv">
                  <button className="icob" aria-label={"Move up " + (i + 1)} disabled={i === 0} onClick={() => move(i, -1)}><Icon n="up" /></button>
                  <button className="icob" aria-label={"Move down " + (i + 1)} disabled={i === draft.items.length - 1} onClick={() => move(i, 1)}><Icon n="down" /></button>
                  <button className="icob" aria-label={"Remove " + (i + 1)} onClick={() => edit((d) => ({ ...d, items: d.items.filter((_, j) => j !== i) }))}><Icon n="trash" /></button>
                </span>
              </li>
            ))}
            {draft.items.length === 0 && <li className="empty">{songs.length ? "No songs in this setlist yet." : "Import a song in the Library first."}</li>}
          </ol>
          <div className="row">
            <button aria-pressed={picking} onClick={() => setPicking(true)}><Icon n="plus" />Add song</button>
            <button className="primary" disabled={!draft.id || !draft.name || draft.items.length === 0} onClick={() => void save()}>Save setlist</button>
            {isSaved && <button className="danger" onClick={() => setDeleting(true)}>Delete setlist</button>}
            <button onClick={close}>Close</button>
          </div>
          {picking && <SongPicker onAdd={addSong} onClose={() => setPicking(false)} />}
          {deleting && draft && (
            <Dialog label="Delete setlist" title={"Delete " + (draft.name || "this setlist") + "?"} danger onCancel={() => setDeleting(false)}>
              <p>The setlist is removed from this PC. Its songs stay in the library.</p>
              <div className="row">
                <button className="danger" onClick={() => void remove(draft.id)}>Delete</button>
                <button onClick={() => setDeleting(false)}>Cancel</button>
              </div>
            </Dialog>
          )}
          {asking && draft && (
            <Dialog label="Unsaved changes" title={"Save the changes to " + (draft.name || "this setlist") + "?"} onCancel={() => setAsking(false)}>
              <div className="row">
                <button className="primary" onClick={() => { setAsking(false); void save(); }}>Save</button>
                <button className="danger" onClick={() => startDraft(null)}>Discard</button>
                <button onClick={() => setAsking(false)}>Keep editing</button>
              </div>
            </Dialog>
          )}
        </div>
      )}
    </>
  );
}
