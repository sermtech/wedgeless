// Library page and the section editor: import a folder or ZIP path into a draft, review roles, mark sections on a bar grid.

import { useContext, useEffect, useRef, useState } from "react";
import type { DeskApi } from "../core/api";
import type { BrowseEntry, BrowseResult, ImportProgress, LibraryGroup, Section, SectionKind, Song, Stem, StemRole } from "../core/protocol";
import { ConnectionLostError, RequestTimeoutError } from "../core/ws-client";
import { ArrangementEditor, arrangementProblem } from "./ArrangementEditor";
import { errorInfo } from "./backend";
import { KINDS, barAt, barsIn, kindWord, onBarLine, parseSectionsText, sampleAt } from "../core/sections-text";
import { sectionStyle } from "../core/section-style";
import { playheadMoves, playheadPosition } from "../core/waveform";
import { Dialog, Field, Icon, ImportCtx, NumField, Page, fmtLen, useCmd, useDesk } from "./ui";

const ROLES: StemRole[] = ["click", "guide", "drums", "percussion", "bass", "keys", "synth", "guitar", "vocals", "pad", "fx", "other"];
/** a section's automatic label: its kind's word, numbered when another section already has it ("Verse", "Verse 2") */
const autoLabel = (sections: Section[], kind: SectionKind, skip = -1) => {
  const taken = new Set(sections.filter((_, j) => j !== skip).map((x) => x.label));
  const base = kindWord(kind);
  if (!taken.has(base)) return base;
  let n = 2;
  while (taken.has(base + " " + n)) n++;
  return base + " " + n;
};
/** `count` section ids the song does not use yet ("section-4", "section-5") */
const newSectionIds = (sections: Section[], count: number): string[] => {
  const out: string[] = [];
  let n = sections.length + 1;
  while (out.length < count) {
    const id = "section-" + n++;
    if (!sections.some((x) => x.id === id) && !out.includes(id)) out.push(id);
  }
  return out;
};
/** true while a label is still the automatic one for its kind (the user has not typed their own) */
const isAutoLabel = (label: string, kind: SectionKind) => new RegExp("^" + kindWord(kind) + "( \\d+)?$").test(label);
const GROUP_OF: Record<StemRole, string | null> = {
  click: null, guide: null, drums: "drums", percussion: "percussion", bass: "bass", keys: "keys", synth: "keys", guitar: "guitars",
  vocals: "bgv", pad: "pads", fx: "pads", other: "other",
};

/** the engine's import notes in fewer, plainer lines */
export function tidyWarnings(warnings: string[]): string[] {
  const out: string[] = [];
  const conv = warnings.map((w) => /converted from (\d+) Hz/.exec(w)?.[1]).filter(Boolean) as string[];
  if (conv.length) out.push(conv.length + (conv.length === 1 ? " stem was" : " stems were") + " converted from " + [...new Set(conv)].join(" and ") + " Hz to 48000 Hz. The original files are untouched.");
  const padded = warnings.filter((w) => /padded with/.test(w)).length;
  if (padded) out.push(padded + (padded === 1 ? " shorter stem was" : " shorter stems were") + " filled with silence to the length of the longest.");
  for (const w of warnings) {
    if (/converted from|padded with|^needs_review/.test(w)) continue;
    out.push(/tempo not found/.test(w) ? "The tempo was not in the folder or file names: it is set to 120 bpm. Type the real tempo before marking sections." : w);
  }
  return out;
}
const niceTitle = (t: string) => (/\s/.test(t) || !/[-_]/.test(t) ? t : t.split(/[-_]+/).filter(Boolean).map((w) => w.slice(0, 1).toUpperCase() + w.slice(1)).join(" "));

/** the twelve keys, flats as the desk writes them */
const KEYS = ["C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B"];
const SHARP: Record<string, string> = { "C#": "Db", "D#": "Eb", "F#": "Gb", "G#": "Ab", "A#": "Bb" };
/** a key moved by semitones, as the copy's key reads: sharps as flats, and the rest of the key ("Am") kept */
export function transposeKey(key: string, semitones: number): string {
  const m = /^([A-G][b#]?)(.*)$/.exec(key.trim());
  const at = m ? KEYS.indexOf(SHARP[m[1]!] ?? m[1]!) : -1;
  return at < 0 || !m ? key : KEYS[(((at + semitones) % 12) + 12) % 12]! + (m[2] ?? "");
}

/** the last part of a path, for a title */
const leaf = (p: string) => p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || p;

/** how far a running import is: the stem being converted and a bar for the whole import */
export function ImportProgressView({ path, p }: { path: string | null; p: ImportProgress | null }) {
  const pct = p?.percent ?? 0;
  return (
    <div className="impprog" data-testid="import-progress" role="status">
      <div className="row between">
        <b>Importing {path ? leaf(path) : "a song"}</b>
        <span className="meta">{pct}%</span>
      </div>
      <div className="pbar" role="progressbar" aria-label="Import progress" aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct}><i style={{ transform: "scaleX(" + pct / 100 + ")" }} /></div>
      <p className="note">{p && p.stem ? "Stem " + p.index + " of " + p.total + ": " + p.stem : p && p.total > 0 && pct >= 90 ? "Finishing: making every stem the same length" : "Reading the folder"}. Every stem is converted once; a long multitrack takes a minute or two. You can keep working.</p>
    </div>
  );
}

/** a song found in the import folders; `song_id` is the saved song it was imported as, or null */
export interface FoundSong { name: string; path: string; song_id: string | null }
const isSong = (e: BrowseEntry) => e.kind === "zip" || e.stems > 0;
const found = (e: BrowseEntry): FoundSong => ({ name: e.name, path: e.path, song_id: e.song_id });

/** the songs directly in a folder, and those one folder deeper inside its folders without stems; nothing further down.
 * A song folder that holds the downloaded ZIP next to its unpacked stems folder is one song: the ZIP is left out. */
export async function findSongs(api: Pick<DeskApi, "browseLibrary">, path: string): Promise<FoundSong[]> {
  const entries = (await api.browseLibrary(path)).entries;
  const deeper = await Promise.all(entries.map((e) => (isSong(e) || e.kind !== "folder" ? null : api.browseLibrary(e.path))));
  const inContainer = (list: BrowseEntry[]) => {
    const unpacked = list.some((x) => x.kind === "folder" && x.stems > 0);
    return list.filter((x) => isSong(x) && !(unpacked && x.kind === "zip")).map(found);
  };
  return entries.flatMap((e, i) => (isSong(e) ? [found(e)] : inContainer(deeper[i]?.entries ?? [])));
}

/** every song in every import folder */
export async function findImportSongs(api: Pick<DeskApi, "browseLibrary">): Promise<FoundSong[]> {
  const roots = (await api.browseLibrary(null)).entries;
  return (await Promise.all(roots.map((r) => findSongs(api, r.path)))).flat();
}

export type SaveOutcome = { ok: true; id: string; title: string } | { ok: false; code: string; message: string };

/** the code of a failed import or save when the engine did not answer: the socket closed or no reply came */
export const CONNECTION_LOST = "connection_lost";

/** imports a folder or ZIP and saves the draft as it came; a refusal (`needs_review`: a stem has no role) comes back, nothing is saved */
export async function importAndSave(api: Pick<DeskApi, "importSong" | "saveSong">, path: string): Promise<SaveOutcome> {
  try {
    const { song } = await api.importSong(path);
    await api.saveSong(song);
    return { ok: true, id: song.id, title: song.title };
  } catch (e) {
    const { code, message } = errorInfo(e);
    return { ok: false, code: e instanceof ConnectionLostError || e instanceof RequestTimeoutError ? CONNECTION_LOST : code, message };
  }
}

/** the engine's progress push for the import that is running now */
export function useImportProgress(): ImportProgress | null {
  const { api } = useDesk();
  const [p, setP] = useState<ImportProgress | null>(null);
  useEffect(() => api.onImportProgress((x) => setP(x.state === "running" ? x : null)), [api]);
  return p;
}

/** how an "Import all" run stands: the song being imported, or the summary */
interface AllRun {
  running: boolean; stopped: boolean; n: number; total: number; current: FoundSong | null;
  imported: string[]; skipped: number; needsRole: string[]; failed: { name: string; message: string }[]; notTried: string[];
}

/** picks a song folder or ZIP on the PC from inside the import folders (library.browse); nothing is typed */
function FolderBrowser({ onImport, onClose }: { onImport: (path: string) => void; onClose: () => void }) {
  const { api } = useDesk();
  const [list, setList] = useState<BrowseResult | null>(null);
  const [err, setErr] = useState<{ code: string; message: string } | null>(null);
  const [all, setAll] = useState<AllRun | null>(null);
  const progress = useImportProgress();
  const stop = useRef(false);
  useEffect(() => () => { stop.current = true; }, []); // closing the browser ends a run after its current song
  const go = (path: string | null) => {
    api.browseLibrary(path).then((r) => { setList(r); setErr(null); }, (e: unknown) => { const { code, message } = errorInfo(e); setErr({ code, message }); });
  };
  useEffect(() => go(null), []); // eslint-disable-line react-hooks/exhaustive-deps
  const atRoots = !list || list.path === null;
  const running = all?.running === true;
  const importAll = async () => {
    const from = list!.path!;
    stop.current = false;
    const run: AllRun = { running: true, stopped: false, n: 0, total: 0, current: null, imported: [], skipped: 0, needsRole: [], failed: [], notTried: [] };
    setAll({ ...run });
    let songs: FoundSong[];
    try { songs = await findSongs(api, from); } catch (e: unknown) { const { code, message } = errorInfo(e); setErr({ code, message }); setAll(null); return; }
    const todo = songs.filter((s) => s.song_id === null);
    run.skipped = songs.length - todo.length;
    run.total = todo.length;
    for (const [i, s] of todo.entries()) {
      run.n++;
      setAll({ ...run, current: s });
      const r = await importAndSave(api, s.path);
      if (r.ok) run.imported.push(s.name);
      else if (r.code === "needs_review") run.needsRole.push(s.name);
      else run.failed.push({ name: s.name, message: r.message });
      if (!r.ok && r.code === CONNECTION_LOST) { run.notTried = todo.slice(i + 1).map((x) => x.name); break; } // the later songs would only fail the same way
      if (stop.current) { run.stopped = true; break; }
    }
    run.running = false;
    setAll({ ...run });
    go(from); // the saved songs now show "In library"
  };
  return (
    <section className="browser" aria-label="Folder browser">
      <div className="bhead">
        <button className="icob" aria-label="Up one folder" title="Up one folder" disabled={atRoots} onClick={() => go(list?.parent ?? null)}><Icon n="back" /></button>
        <p className="bpath" title={list?.path ?? ""}>{atRoots ? "Folders you can import from" : list!.path}</p>
        {!atRoots && !running && list!.entries.length > 0 && <button className="sm" onClick={() => void importAll()}>Import all</button>}
        <button className="sm" onClick={onClose}>Close</button>
      </div>
      {all && running && (
        <div role="status">
          <p data-testid="import-all-now"><b>{all.current ? "Importing " + all.n + " of " + all.total + ": " + all.current.name : "Looking for songs"}</b></p>
          {all.current && <ImportProgressView path={all.current.path} p={progress} />}
          <button className="sm" onClick={() => { stop.current = true; }}>Stop</button>
        </div>
      )}
      {all && !running && (
        <div className="impsum" role="status" data-testid="import-all-summary">
          <p>{all.stopped ? "Stopped after " + all.n + " of " + all.total + "." : "Done."}</p>
          <p>Imported {all.imported.length}{all.imported.length ? ": " + all.imported.join(", ") : ""}</p>
          <p>Already in the library, skipped: {all.skipped}</p>
          {all.needsRole.length > 0 && <p>Needs a role, not saved: {all.needsRole.join(", ")}. Open each in the Library to give every stem a role.</p>}
          {all.notTried.length > 0 && <p>Connection lost: not tried: {all.notTried.join(", ")}.</p>}
          {all.failed.map((f) => <p key={f.name}>Failed: {f.name}: {f.message}</p>)}
          <button className="sm" onClick={() => setAll(null)}>Dismiss</button>
        </div>
      )}
      {err && <p className="banner bad" role="alert" data-code={err.code}><Icon n="warn" /><span>{err.message}</span></p>}
      <ul className="blist">
        {(list?.entries ?? []).map((e) => {
          const name = atRoots ? e.path : e.name;
          const canImport = e.kind === "zip" || e.stems > 0;
          return (
            <li key={e.path}>
              <span className="sico" aria-hidden="true"><Icon n={e.kind === "zip" ? "zip" : "folder"} /></span>
              <div><b>{name}</b><small>{e.kind === "zip" ? "ZIP file" : e.stems > 0 ? e.stems + (e.stems === 1 ? " stem" : " stems") : "Folder"}</small></div>
              {e.song_id !== null && <span className="pill ok">In library</span>}
              {e.kind === "folder" && <button className={canImport ? "" : "wideopen"} disabled={running} aria-label={"Open " + name} onClick={() => go(e.path)}>Open<Icon n="right" /></button>}
              {canImport && <button className="primary" aria-label={"Import " + name} disabled={running} onClick={() => onImport(e.path)}>Import</button>}
            </li>
          );
        })}
        {list && list.entries.length === 0 && <li className="empty">{atRoots ? "No import folder is set. Add one under Folders you can import from." : "No folders or ZIP files here."}</li>}
        {!list && !err && <li className="empty">Reading the folders...</li>}
      </ul>
    </section>
  );
}

export function LibraryPage() {
  const { api, snap, state } = useDesk();
  const cmd = useCmd();
  const job = useContext(ImportCtx);
  const busy = job.busy;
  const [browsing, setBrowsing] = useState(false);
  const [find, setFind] = useState(""); // the songs table shows the titles and artists that hold these letters
  const [draft, setDraft] = useState<{ song: Song; warnings: string[]; isNew: boolean; updates: boolean } | null>(null);
  const [groups, setGroups] = useState<LibraryGroup[] | null>(null);
  const [libPath, setLibPath] = useState<string | null>(null);
  const [newRoot, setNewRoot] = useState("");
  const [del, setDel] = useState<{ id: string; title: string; err: { code: string; message: string } | null; busy: boolean } | null>(null);
  const [deleted, setDeleted] = useState<string | null>(null);
  const [copy, setCopy] = useState<{ id: string; title: string; key: string | null; bpm: number } | null>(null);
  const [copied, setCopied] = useState<string | null>(null);
  const shownGroups = groups ?? snap.catalog.library.groups;
  const roots = state.import_roots ?? [];
  const sameDir = (a: string, b: string) => a.replace(/[\\/]+$/, "").replace(/\\/g, "/").toLowerCase() === b.replace(/[\\/]+$/, "").replace(/\\/g, "/").toLowerCase();
  // the setting is every root but the library folder, which is always one
  const setting = roots.filter((r) => !sameDir(r, state.library_path));
  const openSong = async (id: string) => {
    const song = await cmd(() => api.getSong(id));
    if (song) setDraft({ song, warnings: [], isNew: false, updates: false });
  };
  // the import runs in the shell (it outlives this page); its result opens here as a draft
  useEffect(() => {
    if (!job.done) return;
    const song = job.done.song as Song;
    const updates = job.done.updates === true;
    setDraft({ song: updates ? song : { ...song, title: niceTitle(song.title) }, warnings: tidyWarnings(job.done.warnings), isNew: true, updates });
    job.take();
  }, [job.done]); // eslint-disable-line react-hooks/exhaustive-deps
  const doDelete = async () => {
    if (!del) return;
    setDel({ ...del, busy: true, err: null });
    try {
      const r = await api.deleteSong(del.id);
      setDeleted(del.title + " is deleted." + (r.setlists.length ? " It was also taken out of: " + r.setlists.join(", ") + "." : ""));
      setDel(null);
    } catch (e) {
      const { code, message } = errorInfo(e);
      setDel({ ...del, busy: false, err: { code, message } });
    }
  };
  if (draft) return <div className="page"><SongEditor key={draft.song.id} start={draft} groups={snap.catalog.library.groups} onClose={() => setDraft(null)} /></div>;
  return (
    <Page title="Music on this PC" sub="Import the stems you own. A song can be played once it is reviewed and saved.">
      <section className="card" aria-label="Import">
        <div className="row between">
          <div className="cardhead"><h3>Import a song</h3>
            <p className="note">Pick the folder or ZIP of WAV or AIFF stems. Click and guide stems are found by name and only ever go to ears. Importing the same folder again updates that song.</p></div>
          {!browsing && !busy && <button className="primary" onClick={() => setBrowsing(true)}><Icon n="folder" />Choose a folder</button>}
        </div>
        {busy && <ImportProgressView path={job.path} p={job.progress} />}
        {browsing && !busy && <FolderBrowser onClose={() => setBrowsing(false)} onImport={(p) => { setBrowsing(false); setDeleted(null); job.start(p); }} />}
        <details className="sub-details">
          <summary>Folders you can import from</summary>
          <div className="rootsbox" role="group" aria-label="Import folders">
            <p className="note">Songs can only be imported from inside these folders on this PC. The library folder is always one of them.</p>
            <ul className="roots">
              {roots.map((r) => {
                const isLib = sameDir(r, state.library_path);
                return (
                  <li key={r}><Icon n="folder" /><span>{r}</span>
                    {isLib ? <span className="pill off">Library</span>
                      : <button className="sm" aria-label={"Remove " + r} onClick={() => void cmd(() => api.setImportRoots(setting.filter((x) => x !== r)))}>Remove</button>}</li>
                );
              })}
            </ul>
            <form className="row" onSubmit={(e) => { e.preventDefault(); const p = newRoot.trim().replace(/^"|"$/g, ""); if (p) void cmd(async () => { await api.setImportRoots([...setting, p]); setNewRoot(""); }); }}>
              <input className="grow" aria-label="Folder to add" placeholder="D:/Multitracks" value={newRoot} onChange={(e) => setNewRoot(e.target.value)} />
              <button type="submit" disabled={!newRoot.trim()}>Add folder</button>
            </form>
          </div>
        </details>
      </section>
      <section className="card" aria-label="Songs">
        <h3>Songs</h3>
        {deleted && <p className="banner info" role="status"><Icon n="check" /><span>{deleted}</span><button aria-label="Dismiss" onClick={() => setDeleted(null)}><Icon n="close" /></button></p>}
        {copied && <p className="banner info" role="status" data-testid="copied"><Icon n="check" /><span>{copied}</span><button aria-label="Dismiss the copy note" onClick={() => setCopied(null)}><Icon n="close" /></button></p>}
        {snap.catalog.songs.length > 0 && (
          <div className="songfind">
            <label className="findbox"><Icon n="search" /><input type="search" aria-label="Find a song" placeholder="Find a song" value={find} onChange={(e) => setFind(e.target.value)} /></label>
            <span className="note">{snap.catalog.songs.length === 1 ? "1 song" : snap.catalog.songs.length + " songs"}, {snap.catalog.songs.filter((s) => s.sections.length > 0).length} with sections</span>
          </div>
        )}
        {snap.catalog.songs.length > 0 && <div className="songhead" aria-hidden="true"><span>Song</span><span>Key</span><span>BPM</span><span>Length</span><span>Sections</span><span /></div>}
        <ul className="songs">
          {snap.catalog.songs.filter((s) => (s.title + " " + s.artist).toLowerCase().includes(find.trim().toLowerCase())).map((s) => (
            <li key={s.id}>
              <span className="sico" aria-hidden="true"><Icon n="note" /></span>
              <div><b title={s.title}>{s.title}</b>{s.sections.length === 0 && <span className="pill warn">Mark sections to jump and loop</span>}
                <small>{[s.artist, s.key ? "key " + s.key : "", s.bpm + " bpm", fmtLen(s.length_samples), s.sections.length === 0 ? "no sections yet" : s.sections.length + " sections"].filter(Boolean).join(", ")}</small></div>
              {/* the same facts as figures in columns (the sentence above stays for a screen reader) */}
              <span className="scell" aria-hidden="true" data-word={s.key ?? ""} />
              <span className="scell" aria-hidden="true" data-word={s.sections.length === 0 && s.bpm === 120 ? "" : String(s.bpm)} />
              <span className="scell" aria-hidden="true" data-word={fmtLen(s.length_samples)} />
              <span className="scell" aria-hidden="true" data-word={s.sections.length === 0 ? "" : String(s.sections.length)} />
              <button aria-label={"Edit " + s.title} onClick={() => void openSong(s.id)}>Edit</button>
              <button className="sm" aria-label={"Make a copy of " + s.title + " in another key or tempo"} title="A copy in another key or tempo" onClick={() => setCopy({ id: s.id, title: s.title, key: s.key, bpm: s.bpm })}>Make a copy</button>
              <button className="icob" aria-label={"Delete " + s.title} title="Delete this song" onClick={() => setDel({ id: s.id, title: s.title, err: null, busy: false })}><Icon n="trash" /></button>
            </li>
          ))}
          {snap.catalog.songs.length === 0 && <li className="empty">No songs yet. Choose a folder above to import the first one.</li>}
          {snap.catalog.songs.length > 0 && find.trim() !== "" && !snap.catalog.songs.some((s) => (s.title + " " + s.artist).toLowerCase().includes(find.trim().toLowerCase())) && <li className="empty">No song here has "{find.trim()}" in its title or artist.</li>}
        </ul>
      </section>
      <section className="card" aria-label="Stem groups">
        <h3>Stem groups</h3>
        <p className="note">Every song's stems fall into these groups. The house gets one level per group (Playback) and Routing sends each group to an output.</p>
        <div className="ggrid">
          {shownGroups.map((g, i) => (
            <input key={g.id} aria-label={"Group " + g.id} value={g.name} onChange={(e) => setGroups(shownGroups.map((x, j) => (j === i ? { ...x, name: e.target.value } : x)))} />
          ))}
        </div>
        <div className="row"><button disabled={groups === null} onClick={() => void cmd(() => api.setLibraryGroups(groups!)).then(() => setGroups(null))}>Save names</button>
          {groups !== null && <button onClick={() => setGroups(null)}>Undo changes</button>}</div>
      </section>
      <details className="card" aria-label="Library folder">
        <summary>Library folder</summary>
        <p className="note">Where the converted songs and setlists are kept on this PC.</p>
        <div className="row">
          <input className="grow" aria-label="Library folder path" value={libPath ?? state.library_path} onChange={(e) => setLibPath(e.target.value)} />
          <button disabled={libPath === null} onClick={() => void cmd(() => api.setLibraryPath(libPath!)).then(() => setLibPath(null))}>Use this folder</button>
        </div>
      </details>
      {copy && <CopyDialog song={copy} onClose={() => setCopy(null)} onDone={(said) => { setCopy(null); setCopied(said); }} />}
      {del && (
        <Dialog label="Delete song" title={"Delete " + del.title + "?"} danger onCancel={() => setDel(null)}>
          <p>Its converted stems, sections and levels are removed from the library on this PC, and it is taken out of the saved setlists that have it. The folder you imported it from is not touched.</p>
          {del.err && <p className="banner bad" role="alert" data-code={del.err.code}><Icon n="warn" /><span>{del.err.message}</span></p>}
          <div className="row">
            <button className="danger" disabled={del.busy} onClick={() => void doDelete()}>Delete song</button>
            <button onClick={() => setDel(null)}>Cancel</button>
          </div>
        </Dialog>
      )}
    </Page>
  );
}

/** "Make a copy in another key or tempo" (CORE-API 11, 2026-11-30 player phase 6): the render runs like an import, so it
 * reports progress the same way and one job runs at a time; the original stays as it is */
function CopyDialog({ song, onDone, onClose }: { song: { id: string; title: string; key: string | null; bpm: number }; onDone: (said: string) => void; onClose: () => void }) {
  const { api } = useDesk();
  const progress = useImportProgress();
  const [semi, setSemi] = useState(0);
  const [pct, setPct] = useState(100);
  const [running, setRunning] = useState(false);
  const [err, setErr] = useState<{ code: string; message: string } | null>(null);
  const gone = useRef(false); // Cancel: the render's answer must not close a dialog that is already gone
  useEffect(() => () => { gone.current = true; }, []);
  const key = song.key ? transposeKey(song.key, semi) : null;
  const bpm = Math.max(1, Math.round((song.bpm * pct) / 100));
  const neutral = semi === 0 && pct === 100;
  const start = async () => {
    setRunning(true);
    setErr(null);
    try {
      await api.renderCopy(song.id, semi, pct);
      if (gone.current) return;
      onDone(song.title + " (" + (key ?? "same key") + ", " + bpm + " bpm) is in the library.");
    } catch (e) {
      const { code, message } = errorInfo(e);
      if (gone.current) return;
      setRunning(false);
      setErr({ code, message: code === "busy" ? "An import or another copy is running. Wait for it to finish." : message });
    }
  };
  const cancel = () => {
    gone.current = true;
    void api.renderCancel().catch(() => undefined);
    onClose();
  };
  const pctNow = progress?.percent ?? 0;
  return (
    <Dialog label="Make a copy" title={"Make a copy of " + song.title + "?"} onCancel={() => (running ? cancel() : onClose())}>
      <p className="note">Takes a few minutes. The original stays as it is. Listen before you use it on Sunday.</p>
      <div className="row copyrow">
        <Field label="Semitones"><NumField bare label="Semitones" value={semi} min={-6} max={6} onCommit={(v) => setSemi(Math.round(v))} /></Field>
        <Field label="Tempo percent"><NumField bare label="Tempo percent" value={pct} min={75} max={125} onCommit={(v) => setPct(Math.round(v))} /></Field>
      </div>
      <p className="note" data-testid="copy-result">
        {key ? "It will be in " + key + ", and run at " + bpm + " bpm." : "It will run at " + bpm + " bpm."}
        {neutral ? " A copy changes the key or the tempo." : ""}
      </p>
      {running && (
        <div className="impprog" data-testid="copy-progress" role="status">
          <div className="row between"><b>Making the copy</b><span className="meta">{pctNow}%</span></div>
          <div className="pbar" role="progressbar" aria-label="Copy progress" aria-valuemin={0} aria-valuemax={100} aria-valuenow={pctNow}><i style={{ transform: "scaleX(" + pctNow / 100 + ")" }} /></div>
          <p className="note">{progress && progress.stem ? "Stem " + progress.index + " of " + progress.total + ": " + progress.stem : "Reading the song"}. Every stem is rendered once; you can keep working.</p>
        </div>
      )}
      {err && <p className="banner bad" role="alert" data-code={err.code}><Icon n="warn" /><span>{err.message}</span></p>}
      <div className="row">
        <button className="primary" disabled={running || neutral} onClick={() => void start()}>Make the copy</button>
        <button onClick={() => (running ? cancel() : onClose())}>{running ? "Cancel" : "Close"}</button>
      </div>
    </Dialog>
  );
}

/** a section's own tempo: an empty box means the tempo before the section carries on, and shows that tempo greyed out */
function SectionTempo({ label, value, carried, onCommit }: { label: string; value: number | null; carried: number; onCommit: (v: number | null) => void }) {
  const [draft, setDraft] = useState<string | null>(null);
  const bad = draft !== null && draft.trim() !== "" && !(Number(draft) >= 20 && Number(draft) <= 300);
  const commit = () => {
    if (draft === null) return;
    if (!bad) onCommit(draft.trim() === "" ? null : Number(draft));
    setDraft(null);
  };
  return (
    <label className="num">
      <input type="number" aria-label={label} aria-invalid={bad || undefined} min={20} max={300} step={0.5} placeholder={String(carried)}
        value={draft ?? (value === null ? "" : String(value))} onChange={(e) => setDraft(e.target.value)}
        onBlur={commit} onKeyDown={(e) => e.key === "Enter" && commit()} />
      {bad && <small className="err">20 to 300</small>}
    </label>
  );
}

function SongEditor({ start, groups, onClose }: { start: { song: Song; warnings: string[]; isNew: boolean; updates: boolean }; groups: LibraryGroup[]; onClose: () => void }) {
  const { api, state, snap } = useDesk();
  const [song, setSong] = useState<Song>(start.song);
  const [err, setErr] = useState<{ code: string; message: string } | null>(null);
  const [sectionsText, setSectionsText] = useState("");
  const [sectionsErr, setSectionsErr] = useState<string | null>(null);
  const [replacing, setReplacing] = useState<Section[] | null>(null); // sections waiting for the Replace/Cancel answer
  const [marked, setMarked] = useState<string | null>(null); // what the last "Mark a section here" press did
  const [tempoErr, setTempoErr] = useState<string | null>(null); // why a section's tempo was refused
  const [moved, setMoved] = useState<string | null>(null); // where a section's tempo went when its start is off the grid
  const tap = useRef<number[]>([]); // when the last "Tap tempo" presses were made
  const transport = state.transport;
  const seg = song.tempo_map[0]!;
  const bpm = seg.bpm;
  const first = song.first_downbeat_sample;
  const totalBars = barsIn(song);
  const needReview = song.stems.filter((s) => s.role === null);
  const hasClick = song.stems.some((s) => s.role === "click");
  const hasGuide = song.stems.some((s) => s.role === "guide");
  const setStem = (i: number, f: (s: Stem) => Stem) => setSong((s) => ({ ...s, stems: s.stems.map((x, j) => (j === i ? f(x) : x)) }));
  const setRole = (i: number, role: StemRole | null) => setStem(i, (s) => {
    const group = role === null ? null : GROUP_OF[role];
    return { ...s, role, group, house: role === null || group === null ? false : true };
  });
  const setSection = (i: number, patch: Partial<Section>) => setSong((s) => ({ ...s, sections: s.sections.map((x, j) => (j === i ? { ...x, ...patch } : x)) }));
  /** where a section's own tempo goes: a tempo_map entry must be ON a bar line (SONG-PACKAGE section 3, and the engine
   * refuses a map that is not), so it is the bar line of the section's start, or the section's first line after it when
   * the start fell off the grid (a retapped tempo moves the bars under the sections) */
  const tempoSpot = (section: Section) => {
    const here = barAt(song, section.start_sample);
    const on = onBarLine(song, section.start_sample);
    return { at: sampleAt(song, on ? Math.round(here) : Math.floor(here) + 1), moved: !on };
  };
  /** the tempo entry in force at a sample: the last one at or before it */
  const tempoBefore = (sample: number) => (song.tempo_map.filter((e) => e.at_sample <= sample).pop() ?? song.tempo_map[0]!).bpm;
  /** a Tap tempo press: from the second one on, the average of the last presses (at most 8) sets the first tempo entry */
  const tapTempo = () => {
    const now = Date.now();
    const last = tap.current[tap.current.length - 1];
    if (last === undefined || now - last > 2000) { tap.current = [now]; return; } // a pause starts again
    const presses = [...tap.current, now].slice(-8);
    tap.current = presses;
    const perBeat = (presses[presses.length - 1]! - presses[0]!) / (presses.length - 1);
    const bpm = Math.min(300, Math.max(20, Math.round((60000 / perBeat) * 2) / 2));
    setSong((s) => ({ ...s, tempo_map: [{ ...s.tempo_map[0]!, bpm }, ...s.tempo_map.slice(1)] }));
  };
  /** a section's own tempo: a tempo_map entry on its bar line (SONG-PACKAGE section 3), which is its start or, when a
   * retapped tempo moved the bars under it, the section's first bar line; an empty box removes that entry, so the tempo
   * before the section carries on. A section with no bar line inside it cannot take one: it is refused, naming it. */
  const setSectionTempo = (i: number, bpm: number | null) => {
    const section = song.sections[i]!;
    const spot = tempoSpot(section);
    const map = song.tempo_map;
    const j = map.findIndex((e) => e.at_sample === spot.at);
    setTempoErr(null);
    setMoved(null);
    if (bpm === null) {
      if (j < 0) return; // the tempo before it already carries on
      if (j === 0) { setTempoErr('"' + section.label + '" starts the song: its first tempo stays.'); return; }
      setSong({ ...song, tempo_map: map.filter((_, k) => k !== j) });
      return;
    }
    if (spot.at >= section.end_sample) {
      const bar = Math.round(barAt(song, section.start_sample) * 100) / 100;
      setTempoErr('"' + section.label + '" starts at bar ' + bar + ", which is not on a bar line, and the next bar line is past its end: its tempo cannot change there.");
      return;
    }
    const before = map.filter((e) => e.at_sample < spot.at).pop() ?? map[0]!;
    const entry = { at_sample: spot.at, bpm, ts: j >= 0 ? map[j]!.ts : before.ts };
    if (spot.moved) setMoved('"' + section.label + '" starts off the bar grid: its tempo changes at bar ' + Math.round(barAt(song, spot.at) * 100) / 100 + ".");
    setSong({ ...song, tempo_map: [...map.filter((_, k) => k !== j), entry].sort((a, b) => a.at_sample - b.at_sample) });
  };
  const addSection = () => setSong((s) => {
    const last = s.sections[s.sections.length - 1];
    const startS = last ? last.end_sample : first;
    const endS = Math.min(s.length_samples, sampleAt(s, barAt(s, startS) + 8));
    if (endS <= startS) return s;
    let n = s.sections.length + 1;
    while (s.sections.some((x) => x.id === "section-" + n)) n++;
    return { ...s, sections: [...s.sections, { id: "section-" + n, kind: "custom", label: autoLabel(s.sections, "custom"), start_sample: startS, end_sample: endS }] };
  });
  const applySections = (sections: Section[]) => {
    setSong((s) => ({ ...s, sections }));
    setSectionsErr(null);
    setReplacing(null);
    setSectionsText("");
  };
  // the box's text is read as a whole: a line it cannot read refuses all of it, and a song that has sections asks first
  const useSectionsText = () => {
    const parsed = parseSectionsText(sectionsText, song);
    if (!parsed.ok) { setSectionsErr(parsed.error); return; }
    if (song.sections.length > 0) setReplacing(parsed.sections);
    else applySections(parsed.sections);
  };
  // the playhead between the transport's pushes: the pushed position plus the wall clock since it, as the strip under the top bar
  const pushed = useRef({ position: transport.position, at: 0 });
  useEffect(() => { pushed.current = { position: transport.position, at: performance.now() }; }, [transport]);
  const playingOther = transport.state !== "stopped" && transport.song_id !== song.id
    ? snap.catalog.songs.find((s) => s.id === transport.song_id)?.title ?? transport.song_id : null;
  const whyNot = transport.state === "stopped"
    ? "The song is not playing: start it, then tap along to mark where each part begins."
    : playingOther ? "Another song is playing: " + playingOther + ". Start this one to mark it here." : null;
  /** a press: split the section at the bar line nearest the playhead, or make the first two on a song without sections */
  const markHere = () => {
    const head = playheadPosition(pushed.current.position, playheadMoves(transport) ? performance.now() - pushed.current.at : 0);
    const bar = Math.max(1, Math.round(barAt(song, head)));
    const at = sampleAt(song, bar);
    const starts = song.sections.find((s) => s.start_sample === at);
    if (starts) { setMarked("Nothing was added: bar " + bar + " already starts " + starts.label + "."); return; }
    if (at >= song.length_samples) { setMarked("Nothing was added: bar " + bar + " is past the last bar the song has."); return; }
    const [id, id2] = newSectionIds(song.sections, 2) as [string, string];
    if (song.sections.length === 0) {
      // the first press: the opening becomes a section of its own, and the new one runs from the press to the end
      setSong({ ...song, sections: at > first
        ? [{ id, kind: "custom", label: "Section 1", start_sample: first, end_sample: at }, { id: id2, kind: "custom", label: "New section", start_sample: at, end_sample: song.length_samples }]
        : [{ id, kind: "custom", label: "New section", start_sample: first, end_sample: song.length_samples }] });
      setMarked("New section starts at bar " + bar + ", to the end of the song.");
      return;
    }
    const inside = song.sections.findIndex((s) => s.start_sample < at && at < s.end_sample);
    if (inside >= 0) {
      const was = song.sections[inside]!;
      const sections = [...song.sections];
      sections[inside] = { ...was, end_sample: at };
      sections.splice(inside + 1, 0, { id, kind: "custom", label: "New section", start_sample: at, end_sample: was.end_sample });
      setSong({ ...song, sections });
      setMarked("New section starts at bar " + bar + "; " + was.label + " now ends there.");
      return;
    }
    // no section covers that bar (an unmarked gap or the tail): the new one runs to the next section's start, or the song's end
    const after = song.sections.filter((s) => s.start_sample > at).sort((a, b) => a.start_sample - b.start_sample)[0];
    const end = after ? Math.min(after.start_sample, song.length_samples) : song.length_samples;
    const sections = [...song.sections, { id, kind: "custom" as const, label: "New section", start_sample: at, end_sample: end }]
      .sort((a, b) => a.start_sample - b.start_sample);
    setSong({ ...song, sections });
    setMarked("New section starts at bar " + bar + ".");
  };
  const save = async () => {
    // an arrangement that names a section the song no longer has, or has no blocks, cannot be saved: the sentence names it
    const problem = arrangementProblem(song);
    if (problem) {
      setErr({ code: "not_found", message: problem });
      return;
    }
    try {
      await api.saveSong(song);
      setErr(null);
      onClose();
    } catch (e) {
      const { code, message } = errorInfo(e);
      setErr({ code, message });
    }
  };
  return (
    <section className="card editor" aria-label="Song editor">
      <div className="row between">
        <h3>{start.updates ? "Update: " : start.isNew ? "Draft: " : "Edit: "}{song.title}</h3>
        <div className="row"><button className="primary" onClick={() => void save()}>Save song</button><button onClick={onClose}>Close</button></div>
      </div>
      <p className="note">{start.updates ? "Check the new audio, then save." : start.isNew ? "Check what the import understood, then save. Nothing is playable until it is saved." : "Changes apply when you save."} {fmtLen(song.length_samples)} long, {song.stems.length} stems.</p>
      {start.updates && <p className="banner info" data-testid="update-banner" role="status"><Icon n="info" /><span>This folder was imported before. Saving replaces the audio of this song and keeps its title, tempo, sections and stem settings. Until you save, the old audio stays.</span></p>}
      {start.warnings.map((w, i) => <p key={i} className="banner warn" role="status">{w}</p>)}
      {needReview.length > 0 && <p className="banner warn" data-testid="review-banner">{needReview.length} stem{needReview.length > 1 ? "s" : ""} need a role before this song can be saved.</p>}
      {(!hasClick || !hasGuide) && (
        <p className="note" data-testid="draft-notes">
          {!hasClick && !hasGuide ? "No click or guide in this song: the band hears no click from it." : !hasClick ? "No click in this song." : "No guide in this song."}
        </p>
      )}
      {err && <p className="banner bad" role="alert" data-code={err.code}>{err.message}</p>}
      <div className="fgrid song">
        <Field label="Title"><input aria-label="Title" value={song.title} onChange={(e) => setSong({ ...song, title: e.target.value })} /></Field>
        <Field label="Artist"><input aria-label="Artist" value={song.artist} onChange={(e) => setSong({ ...song, artist: e.target.value })} /></Field>
        <Field label="Key"><input aria-label="Key" value={song.key ?? ""} onChange={(e) => setSong({ ...song, key: e.target.value || null })} /></Field>
        <Field label="Tempo (bpm)"><NumField bare label="Tempo" value={bpm} min={20} max={300} step={0.5} onCommit={(v) => setSong({ ...song, tempo_map: [{ ...seg, bpm: v }, ...song.tempo_map.slice(1)] })} /></Field>
        <Field label="Beats per bar"><NumField bare label="Beats per bar" value={seg.ts[0]} min={1} max={16} onCommit={(v) => setSong({ ...song, tempo_map: [{ ...seg, ts: [v, seg.ts[1]] }, ...song.tempo_map.slice(1)] })} /></Field>
        <Field label="MIDI program"><input type="number" min={0} max={127} placeholder="none" aria-label="MIDI program" value={song.midi.program ?? ""}
          onChange={(e) => setSong({ ...song, midi: { program: e.target.value === "" ? null : Math.min(127, Math.max(0, Number(e.target.value))) } })} /></Field>
      </div>
      <div className="row">
        <button onClick={tapTempo}>Tap tempo</button>
        <span className="note">Tap on each beat: the average of your last taps sets the song's tempo.</span>
      </div>
      <table className="tbl" aria-label="Stems">
        <thead><tr><th>Stem</th><th>Channels</th><th>What it is</th><th>Group</th><th>To the house</th><th>Level</th></tr></thead>
        <tbody>
          {song.stems.map((s, i) => {
            const fixed = s.role === "click" || s.role === "guide";
            return (
              <tr key={s.id} className={s.role === null ? "needs" : ""}>
                <td><b>{s.name}</b>{fixed && <span className="pill warn">ears only</span>}</td><td>{s.channels === 2 ? "stereo" : "mono"}</td>
                <td><select aria-label={"Role of " + s.name} value={s.role ?? ""} onChange={(e) => setRole(i, (e.target.value || null) as StemRole | null)}>
                  <option value="">Pick a role</option>{ROLES.map((r) => <option key={r} value={r}>{r.slice(0, 1).toUpperCase() + r.slice(1)}</option>)}</select></td>
                <td><select aria-label={"Group of " + s.name} value={s.group ?? ""} disabled={fixed || s.role === null} onChange={(e) => setStem(i, (x) => ({ ...x, group: e.target.value || null }))}>
                  <option value="">none</option>{groups.map((g) => <option key={g.id} value={g.id}>{g.name}</option>)}</select></td>
                <td><input type="checkbox" aria-label={"House " + s.name} checked={s.house} disabled={fixed || s.role === null || !s.group} onChange={(e) => setStem(i, (x) => ({ ...x, house: e.target.checked }))} /></td>
                <td><NumField bare label={"Level of " + s.name} value={s.default_db} min={-60} max={10} step={0.5} unit="dB" onCommit={(v) => setStem(i, (x) => ({ ...x, default_db: v }))} /></td>
              </tr>
            );
          })}
        </tbody>
      </table>
      <h4>Sections <small>({totalBars} bars at {bpm} bpm)</small></h4>
      <p className="note">Mark where each part starts and ends, in bars. The leader's phone shows them as buttons to jump to and loop.</p>
      <div className="row">
        <button aria-label="Mark a section here" disabled={whyNot !== null}
          title={whyNot ?? "Split the section the playhead is in, on the nearest bar line"} onClick={markHere}>
          <Icon n="plus" />Mark a section here</button>
        {marked && <span className="note" role="status">{marked}</span>}
      </div>
      <div className="stext">
        <Field label="Sections as text">
          <textarea rows={2} aria-label="Sections as text" placeholder={'Chorus 8, Verse 8, Bridge 4  or  0:41 Chorus, 1:35 Outro'}
            value={sectionsText} onChange={(e) => { setSectionsText(e.target.value); setSectionsErr(null); }} />
        </Field>
        <button onClick={useSectionsText} disabled={!sectionsText.trim()}>Use these sections</button>
      </div>
      <p className="note">Each entry is a label and how many bars it lasts ("Chorus 8"), or a time and a label ("0:41 Chorus"). Separate them with commas or new lines. A bar entry follows the one before it; the first starts at bar 1.</p>
      {sectionsErr && <p className="banner bad" role="alert" data-testid="sections-text-error"><Icon n="warn" /><span>{sectionsErr}</span></p>}
      <div className="timeline" aria-label="Section markers">
        {song.sections.map((s) => (
          <span key={s.id} className={"seg " + sectionStyle(s.kind).cls} title={s.label}
            style={{ left: ((s.start_sample / song.length_samples) * 100) + "%", width: (((s.end_sample - s.start_sample) / song.length_samples) * 100) + "%" }}><i>{s.label}</i></span>
        ))}
      </div>
      <table className="tbl" aria-label="Sections">
        <thead><tr><th>Label</th><th>Kind</th><th>Starts at bar</th><th>Ends at bar</th><th>Tempo</th><th /></tr></thead>
        <tbody>
          {song.sections.map((s, i) => {
            const sb = barAt(song, s.start_sample);
            const off = !onBarLine(song, s.start_sample);
            return (
              <tr key={s.id}>
                <td><input aria-label={"Label " + (i + 1)} value={s.label} onChange={(e) => setSection(i, { label: e.target.value })} /></td>
                <td><select aria-label={"Kind " + (i + 1)} value={s.kind} onChange={(e) => { const kind = e.target.value as SectionKind; setSection(i, isAutoLabel(s.label, s.kind) ? { kind, label: autoLabel(song.sections, kind, i) } : { kind }); }}>{KINDS.map((k) => <option key={k} value={k}>{kindWord(k)}</option>)}</select></td>
                <td><NumField bare label={"Start bar " + (i + 1)} value={Math.round(sb * 100) / 100} min={1} max={totalBars} step={1} onCommit={(v) => setSection(i, { start_sample: sampleAt(song, v) })} />
                  {off && <small className="warn">not on a bar line</small>}</td>
                <td><NumField bare label={"End bar " + (i + 1)} value={Math.round(barAt(song, s.end_sample) * 100) / 100} min={1} max={totalBars + 1} step={1} onCommit={(v) => setSection(i, { end_sample: Math.min(song.length_samples, sampleAt(song, v)) })} /></td>
                <td><SectionTempo label={"Tempo " + (i + 1)} value={song.tempo_map.find((e) => e.at_sample === tempoSpot(s).at)?.bpm ?? null}
                  carried={tempoBefore(tempoSpot(s).at)} onCommit={(v) => setSectionTempo(i, v)} /></td>
                <td><button className="icob" aria-label={"Remove section " + (i + 1)} onClick={() => setSong({ ...song, sections: song.sections.filter((_, j) => j !== i) })}><Icon n="trash" /></button></td>
              </tr>
            );
          })}
        </tbody>
      </table>
      <p className="note">A tempo on a section row changes the bars from that section's first bar line on. Leave it empty and the tempo before it carries on.</p>
      {tempoErr && <p className="banner bad" role="alert" data-testid="tempo-error"><Icon n="warn" /><span>{tempoErr}</span></p>}
      {moved && <p className="banner info" role="status" data-testid="tempo-moved"><Icon n="info" /><span>{moved}</span></p>}
      {song.sections.length === 0 && <p className="empty">No sections yet. Add the first one: it starts at bar 1 and is 8 bars long until you change it.</p>}
      <div className="row">
        <button onClick={addSection}><Icon n="plus" />Add section</button>
      </div>
      <ArrangementEditor song={song} onChange={setSong} />
      {replacing && (
        <Dialog label="Replace the sections" title={"Replace the " + song.sections.length + " sections?"} onCancel={() => setReplacing(null)}>
          <p>The sections this song has now are thrown away and the ones in the box take their place. Nothing is saved until you save the song.</p>
          <div className="row">
            <button className="primary" onClick={() => applySections(replacing)}>Replace</button>
            <button onClick={() => setReplacing(null)}>Cancel</button>
          </div>
        </Dialog>
      )}
    </section>
  );
}
