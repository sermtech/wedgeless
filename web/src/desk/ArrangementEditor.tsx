// The arrangements of a song (CORE-API 11, 2026-11-30 player phase 5, SONG-PACKAGE 3): the list of arrangements, and the
// blocks of the open one as chips in their section's colours, in the order they play. A block keeps its id for good; a new
// one gets an id of its own. The edits are the song editor's: Save song saves them.

import { useRef, useState } from "react";
import type { Arrangement, ArrangementBlock, Song } from "../core/protocol";
import { sectionStyle } from "../core/section-style";
import { barAt, sampleAt } from "../core/sections-text";
import { blockSpans } from "../core/waveform";
import { Dialog, Field, Icon, NumField, fmtLen } from "./ui";

/** why the arrangements on screen cannot be saved, naming the block: a section that was removed, or an arrangement with
 * no blocks at all (song.save refuses both, CORE-API 11, 2026-11-30 player phase 5) */
export function arrangementProblem(song: Song): string | null {
  for (const a of song.arrangements ?? []) {
    const at = a.blocks.findIndex((b) => !song.sections.some((s) => s.id === b.section_id));
    if (at >= 0) return a.name + ", block " + (at + 1) + ": its section was removed. Pick a section for it, or remove the block.";
    if (a.blocks.length === 0) return '"' + a.name + '" has no blocks: add a section to it, or delete the arrangement.';
  }
  return null;
}

/** `prefix`-1, `prefix`-2, ...: the first one no block or arrangement of this song uses */
function freshId(prefix: string, taken: Set<string>): string {
  let n = 1;
  while (taken.has(prefix + "-" + n)) n++;
  taken.add(prefix + "-" + n);
  return prefix + "-" + n;
}

export function ArrangementEditor({ song, onChange }: { song: Song; onChange: (s: Song) => void }) {
  const arrs = song.arrangements ?? [];
  const [openId, setOpenId] = useState<string | null>(arrs[0]?.id ?? null);
  const [pick, setPick] = useState<string | null>(null); // the block whose controls show
  const [renaming, setRenaming] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<Arrangement | null>(null);
  const dragged = useRef<number | null>(null); // the place a block is dragged from
  const arr = arrs.find((a) => a.id === openId) ?? arrs[0] ?? null;
  // every block id of the song is taken: a jump names a block, so no two may share one
  const takenBlocks = () => new Set(arrs.flatMap((a) => a.blocks.map((b) => b.id)));
  const setArrs = (next: Arrangement[]) => onChange({ ...song, arrangements: next });
  const setArr = (f: (a: Arrangement) => Arrangement) => { if (arr) setArrs(arrs.map((a) => (a.id === arr.id ? f(a) : a))); };
  /** one bar's samples where a sample sits (the tempo there, SONG-PACKAGE 4) */
  const barLen = (at: number) => sampleAt(song, barAt(song, at) + 1) - sampleAt(song, barAt(song, at));
  /** where a block plays, and how many bars that is */
  const span = (b: ArrangementBlock) => blockSpans(song, [b])[0] ?? null;
  const bars = (b: ArrangementBlock) => {
    const sp = span(b);
    return sp ? Math.max(1, Math.round((sp.end_sample - sp.start_sample) / barLen(sp.start_sample))) : 0;
  };
  const section = (b: ArrangementBlock) => song.sections.find((s) => s.id === b.section_id);
  /** the bars a section has, counted inside it: they bound From bar and To bar */
  const sectionBars = (b: ArrangementBlock) => {
    const s = section(b);
    return s ? Math.max(1, Math.round(barAt(song, s.end_sample) - barAt(song, s.start_sample))) : 1;
  };
  const total = arr ? arr.blocks.reduce((n, b) => n + bars(b), 0) : 0;
  const totalSamples = arr ? arr.blocks.reduce((n, b) => n + (span(b)?.length_samples ?? 0), 0) : 0;
  const at = arr ? arr.blocks.findIndex((b) => b.id === pick) : -1;
  const open = at >= 0 ? arr!.blocks[at]! : null;

  const setBlock = (patch: Partial<ArrangementBlock>) =>
    setArr((a) => ({ ...a, blocks: a.blocks.map((b) => (b.id === pick ? { ...b, ...patch } : b)) }));
  const moveBy = (i: number, by: -1 | 1) => setArr((a) => {
    const j = i + by;
    if (j < 0 || j >= a.blocks.length) return a;
    const blocks = [...a.blocks];
    [blocks[i], blocks[j]] = [blocks[j]!, blocks[i]!];
    return { ...a, blocks };
  });
  const dropAt = (to: number) => {
    const from = dragged.current;
    dragged.current = null;
    if (from === null || from === to) return;
    setArr((a) => {
      const blocks = [...a.blocks];
      const [moved] = blocks.splice(from, 1);
      blocks.splice(to, 0, moved!);
      return { ...a, blocks };
    });
  };
  const newArrangement = () => {
    const ids = new Set(arrs.map((a) => a.id));
    const names = new Set(arrs.map((a) => a.name));
    let name = "New arrangement";
    for (let n = 2; names.has(name); n++) name = "New arrangement " + n;
    const taken = takenBlocks();
    const blocks = song.sections.map((s) => ({ id: freshId("blk", taken), section_id: s.id }));
    const a: Arrangement = { id: freshId("arr", ids), name, blocks };
    setArrs([...arrs, a]);
    setOpenId(a.id);
    setPick(null);
  };
  const duplicate = (a: Arrangement) => {
    const ids = new Set(arrs.map((x) => x.id));
    const names = new Set(arrs.map((x) => x.name));
    let name = a.name + " copy";
    for (let n = 2; names.has(name); n++) name = a.name + " copy " + n;
    const taken = takenBlocks();
    const copy: Arrangement = { id: freshId("arr", ids), name, blocks: a.blocks.map((b) => ({ ...b, id: freshId("blk", taken) })) };
    setArrs([...arrs, copy]);
    setOpenId(copy.id);
    setPick(null);
  };
  const removeArrangement = (a: Arrangement) => {
    setArrs(arrs.filter((x) => x.id !== a.id));
    setDeleting(null);
    setPick(null);
    if (openId === a.id) setOpenId(arrs.find((x) => x.id !== a.id)?.id ?? null);
  };
  const rename = (a: Arrangement, name: string) => {
    const clean = name.trim();
    setRenaming(null);
    if (clean && clean !== a.name) setArrs(arrs.map((x) => (x.id === a.id ? { ...x, name: clean } : x)));
  };

  return (
    <div className="arrbox">
      <h4>Arrangements <small>for a Sunday radio edit, or any order of the sections</small></h4>
      <p className="note">A setlist row plays an arrangement instead of the recording. Its blocks play in this order; a block keeps a section's place once it is saved.</p>
      <ul className="arrs" aria-label="Arrangements">
        {arrs.map((a) => (
          <li key={a.id} className={a.id === arr?.id ? "now" : ""}>
            {renaming === a.id
              ? <input aria-label={"Name of " + a.name} defaultValue={a.name} autoFocus
                onKeyDown={(e) => { if (e.key === "Enter") rename(a, e.currentTarget.value); if (e.key === "Escape") setRenaming(null); }}
                onBlur={(e) => rename(a, e.currentTarget.value)} />
              : <>
                <button className="aname" aria-label={"Open " + a.name} aria-pressed={a.id === arr?.id}
                  onClick={() => { setOpenId(a.id); setPick(null); }}>{a.name}</button>
                <button className="sm" aria-label={"Rename " + a.name} onClick={() => setRenaming(a.id)}>Rename</button>
                <button className="sm" aria-label={"Duplicate " + a.name} onClick={() => duplicate(a)}>Duplicate</button>
                <button className="sm" aria-label={"Delete " + a.name} onClick={() => setDeleting(a)}>Delete</button>
              </>}
          </li>
        ))}
        {arrs.length === 0 && <li className="empty">No arrangements: this song plays as it was recorded.</li>}
      </ul>
      <div className="row">
        <button onClick={newArrangement}><Icon n="plus" />New arrangement</button>
        <span className="note">A new one is every section, in the order they were recorded.</span>
      </div>
      {arr && (
        <section className="arr" aria-label={"Arrangement " + arr.name}>
          <ul className="achips" data-testid="arr-blocks">
            {arr.blocks.map((b, i) => {
              const s = section(b);
              const look = sectionStyle(s ? s.kind : "custom");
              const label = s ? s.label : "Section removed";
              return (
                <li key={b.id} onDragOver={(e) => { if (dragged.current !== null) e.preventDefault(); }} onDrop={() => dropAt(i)}>
                  <div className={"achip " + look.cls + (b.id === pick ? " now" : "") + (s ? "" : " gone")}>
                    <button type="button" className="grab" draggable aria-label={"Move " + label + " by hand"} title="Drag to move it"
                      onDragStart={() => { dragged.current = i; }} onDragEnd={() => { dragged.current = null; }}><Icon n="drag" /></button>
                    <button type="button" className="achipname" aria-pressed={b.id === pick} onClick={() => setPick(b.id)}
                      onKeyDown={(e) => { if (e.altKey && (e.key === "ArrowLeft" || e.key === "ArrowRight")) { e.preventDefault(); moveBy(i, e.key === "ArrowLeft" ? -1 : 1); } }}>
                      <span>{label}</span>{s && <> <small>{bars(b)} bars</small></>}
                    </button>
                  </div>
                </li>
              );
            })}
            {arr.blocks.length === 0 && <li className="empty">No blocks: add a section below.</li>}
          </ul>
          <p className="note" data-testid="arr-total">{arr.blocks.length} block{arr.blocks.length === 1 ? "" : "s"}, {total} bars, {fmtLen(totalSamples)}</p>
          {open && (
            <div className="ablock" role="group" aria-label={"Block " + (at + 1) + " of " + arr.name}>
              <div className="row">
                <button disabled={at === 0} onClick={() => moveBy(at, -1)}>Earlier</button>
                <button disabled={at === arr.blocks.length - 1} onClick={() => moveBy(at, 1)}>Later</button>
                <button onClick={() => { const id = freshId("blk", takenBlocks()); setArr((a) => { const blocks = [...a.blocks]; blocks.splice(at + 1, 0, { ...open, id }); return { ...a, blocks }; }); setPick(id); }}>Duplicate block</button>
                <button onClick={() => { setArr((a) => ({ ...a, blocks: a.blocks.filter((x) => x.id !== open.id) })); setPick(null); }}>Remove block</button>
              </div>
              {section(open) && (
                <div className="row">
                  <Field label="From bar"><NumField bare key={open.id + "f"} label="From bar" value={open.from_bar ?? 1} min={1} max={open.to_bar ?? sectionBars(open)}
                    onCommit={(v) => setBlock({ from_bar: v > 1 ? Math.round(v) : undefined })} /></Field>
                  <Field label="To bar"><NumField bare key={open.id + "t"} label="To bar" value={open.to_bar ?? sectionBars(open)} min={open.from_bar ?? 1} max={sectionBars(open)}
                    onCommit={(v) => setBlock({ to_bar: v >= sectionBars(open) ? undefined : Math.round(v) })} /></Field>
                  <label className="fld">Pickup: start
                    <select aria-label="Pickup beats" value={open.early_beats ?? 0} onChange={(e) => setBlock({ early_beats: Number(e.target.value) || undefined })}>
                      {[0, 1, 2, 3, 4].map((n) => <option key={n} value={n}>{n}</option>)}
                    </select>
                    beats early</label>
                </div>
              )}
            </div>
          )}
          <div className="addsec" role="group" aria-label="Add a section">
            <span>Add section</span>
            {song.sections.map((s) => (
              <button key={s.id} className="sm" aria-label={"Add " + s.label}
                onClick={() => { const id = freshId("blk", takenBlocks()); setArr((a) => ({ ...a, blocks: [...a.blocks, { id, section_id: s.id }] })); setPick(id); }}>{s.label}</button>
            ))}
            {song.sections.length === 0 && <span className="note">Mark a section above first.</span>}
          </div>
        </section>
      )}
      {deleting && (
        <Dialog label="Delete the arrangement" title={"Delete " + deleting.name + "?"} danger onCancel={() => setDeleting(null)}>
          <p>{deleting.name} is taken out of this song, and the setlist rows that played it play the recording as it is. Nothing is saved until you save the song.</p>
          <div className="row">
            <button className="danger" onClick={() => removeArrangement(deleting)}>Delete arrangement</button>
            <button onClick={() => setDeleting(null)}>Cancel</button>
          </div>
        </Dialog>
      )}
    </div>
  );
}
