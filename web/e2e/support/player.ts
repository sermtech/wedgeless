// Helpers for the player stories (docs/PLAN-PLAYER.md sections 1 and 6): short songs imported with known sections, a
// setlist with its transitions and arrangements, the queue strip's text, the pad's WAVs, and the desk's window sizes.
// Everything goes through the visible UI, as support/desk.ts and support/sunday.ts do.
import type { Locator, Page } from "@playwright/test";
import { expect } from "@playwright/test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { backToLive, goTo, openPlan } from "./desk";
import { loadSetlist, stopIfPlaying } from "./sunday";
import { wav } from "./wav";

/** the sections the player stories use by name */
export const INTRO = "Intro";
export const CHORUS = "Chorus";
/** the folders the stories import (the importer drops the tempo word from the title: "Wedgeless Short 120bpm" is
 * titled "Wedgeless Short") */
export const SHORT_FOLDER = "Wedgeless Short 120bpm"; // 8 s: Intro 2, Chorus 2, key D
export const SHORT2_FOLDER = "Wedgeless Short Two 120bpm"; // the same audio: Verse 2, Chorus 2, key G

/** the titles of the songs the library holds, in its order */
export async function songTitles(desk: Page): Promise<string[]> {
  await goTo(desk, "Library");
  const titles: string[] = [];
  const songs = desk.getByRole("region", { name: "Songs", exact: true }).locator("li b");
  for (let i = 0; i < (await songs.count()); i++) titles.push(((await songs.nth(i).innerText()) ?? "").trim());
  return titles;
}

/** one row of a setlist being built */
export interface Row {
  song: string;
  /** "stop" | "auto_next" | "crossfade" | "overlap" | "click_on" */
  transition?: string;
  /** the transition's length in seconds (crossfade and overlap only) */
  seconds?: number;
  /** a section label the transition ends after ("the whole song" when absent) */
  endAfter?: string;
  countIn?: 0 | 1 | 2;
  arrangement?: string;
  startSection?: string;
}

/** the queue strip under the top bar (on the desk) and the leader's queue line (on a phone) */
export function queueStrip(page: Page): Locator {
  return page.getByRole("group", { name: "Queue", exact: true });
}

/** the sections pane's buttons, in order (the desk) */
export function sectionButtons(desk: Page): Locator {
  return desk.getByRole("list", { name: "Sections", exact: true }).getByRole("button", { name: /^Jump to / });
}

/** the labels of the sections the desk shows, in order */
export async function sectionLabels(desk: Page): Promise<string[]> {
  const out: string[] = [];
  const buttons = sectionButtons(desk);
  for (let i = 0; i < (await buttons.count()); i++) {
    out.push((((await buttons.nth(i).getAttribute("aria-label")) ?? "").replace(/^Jump to /, "")).trim());
  }
  return out;
}

/** the rows of the live setlist ("Setlist now"), as their own texts */
export function setlistRows(desk: Page): Locator {
  return desk.getByRole("region", { name: "Setlist now" }).locator("li");
}

/** which row of the loaded setlist carries a word ("Now", "Next", "Ready"), 0-based; -1 when none does */
export async function rowWith(desk: Page, word: string): Promise<number> {
  const rows = setlistRows(desk);
  for (let i = 0; i < (await rows.count()); i++) {
    const pill = rows.nth(i).locator(".pill", { hasText: new RegExp("^" + word + "$") });
    if ((await pill.count()) > 0) return i;
  }
  return -1;
}

/** a folder as the engine shows it: saved in canonical form, with the system's separators */
export const shownFolder = (path: string) => (process.platform === "win32" ? path.replace(/\//g, "\\") : path);

/** makes a folder one of the folders the desk may import from */
export async function addImportRoot(desk: Page, path: string): Promise<void> {
  await goTo(desk, "Library");
  const roots = desk.getByRole("group", { name: "Import folders" });
  if (!(await roots.isVisible())) await desk.getByText("Folders you can import from").click();
  if ((await roots.getByText(shownFolder(path), { exact: true }).count()) === 0) {
    await roots.getByLabel("Folder to add").fill(path);
    await roots.getByRole("button", { name: "Add folder" }).click();
  }
  await expect(roots.getByText(shownFolder(path), { exact: true })).toBeVisible();
}

/** picks a song folder of one import folder in the folder browser and starts its import */
export async function importFrom(desk: Page, root: string, folder: string): Promise<void> {
  await goTo(desk, "Library");
  await desk.getByRole("button", { name: "Choose a folder" }).click();
  const browser = desk.getByRole("region", { name: "Folder browser" });
  await browser.getByRole("button", { name: "Open " + shownFolder(root), exact: true }).click();
  await browser.getByRole("button", { name: "Import " + folder, exact: true }).click();
}

/** imports a song folder of `root`, gives it these sections and a key, saves it; returns its title */
export async function importSong(desk: Page, root: string, folder: string, sections: string, key?: string): Promise<string> {
  await importFrom(desk, root, folder);
  const editor = desk.getByRole("region", { name: "Song editor" });
  await expect(editor).toBeVisible();
  const title = await editor.getByLabel("Title").inputValue();
  await editor.getByLabel("Sections as text").fill(sections);
  await editor.getByRole("button", { name: "Use these sections" }).click();
  const replace = desk.getByRole("dialog", { name: "Replace the sections" }).getByRole("button", { name: "Replace" });
  if ((await replace.count()) > 0) await replace.click();
  if (key) await editor.getByLabel("Key", { exact: true }).fill(key);
  await editor.getByRole("button", { name: "Save song" }).click();
  await expect(editor).toHaveCount(0);
  return title;
}

/** the song editor of a saved song, open on the Library page */
export async function openSong(desk: Page, title: string): Promise<Locator> {
  await goTo(desk, "Library");
  await desk.getByRole("button", { name: "Edit " + title, exact: true }).click();
  const editor = desk.getByRole("region", { name: "Song editor" });
  await expect(editor).toBeVisible();
  return editor;
}

/** makes and loads a setlist of these rows; the desk ends on the live setlist, stopped */
export async function makeSetlist(desk: Page, name: string, rows: Row[]): Promise<void> {
  await stopIfPlaying(desk); // the engine swaps a setlist only under a stopped transport
  await goTo(desk, "Playback");
  const lists = await openPlan(desk);
  await lists.getByRole("button", { name: "New setlist" }).click();
  await lists.getByLabel("Name").fill(name);
  await lists.getByRole("button", { name: "Add song", exact: true }).click();
  const picker = lists.getByRole("region", { name: "Add a song" });
  for (const r of rows) await picker.getByRole("button", { name: "Add " + r.song, exact: true }).click();
  await picker.getByRole("button", { name: "Close" }).click();
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i]!;
    const n = i + 1;
    if (i > 0) await lists.getByLabel("Song " + n).selectOption({ label: r.song });
    if (r.countIn !== undefined) await lists.getByLabel("Count-in " + n).selectOption(String(r.countIn));
    if (r.startSection) await lists.getByLabel("Start section " + n).selectOption({ label: "From " + r.startSection });
    if (r.arrangement) await lists.getByLabel("Plays " + n).selectOption({ label: r.arrangement });
    if (r.transition) await lists.getByLabel("Transition " + n).selectOption(r.transition);
    if (r.seconds !== undefined) {
      const box = lists.getByLabel("Transition length " + n);
      await box.fill(String(r.seconds));
      await box.press("Tab");
    }
    if (r.endAfter) await lists.getByLabel("Ends after " + n).selectOption({ label: r.endAfter });
  }
  await lists.getByRole("button", { name: "Save setlist" }).click();
  await expect(lists.getByRole("button", { name, exact: true })).toBeVisible();
  await loadSetlist(desk, name);
}

/** moves row `n` (1-based) one place, in the setlist editor that Plan shows */
export async function moveRow(desk: Page, n: number, by: "up" | "down"): Promise<void> {
  const lists = await openPlan(desk);
  await lists.getByRole("button", { name: (by === "up" ? "Move up " : "Move down ") + n, exact: true }).click();
}

/** the library folder the desk is using (the pad's WAVs are written into it), from the Library page's own disclosure */
export async function libraryPath(desk: Page): Promise<string> {
  await goTo(desk, "Library");
  const box = desk.getByLabel("Library folder path");
  if (!(await box.isVisible())) await desk.getByText("Library folder", { exact: true }).click();
  await expect(box).toBeVisible();
  return box.inputValue();
}

/** writes <library>/pads/<id>/<KEY>.wav for every key: 6 s of a sine each, so the pad has a sound to play */
export function writePadSounds(library: string, id: string, seconds = 6): string {
  const dir = join(library, "pads", id);
  mkdirSync(dir, { recursive: true });
  const n = 48000 * seconds;
  for (const key of ["C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B"]) {
    const a = new Float32Array(n);
    for (let i = 0; i < n; i++) a[i] = 0.2 * Math.sin((2 * Math.PI * 220 * i) / 48000);
    writeFileSync(join(dir, key + ".wav"), wav(a));
  }
  return dir;
}

/** the desk is on the live setlist of the Playback page, out of the plan */
export async function backToLivePane(desk: Page): Promise<void> {
  await backToLive(desk);
}

/** every message the page sends to the engine from now on, in order (to prove a press sent nothing). The desk is
 * reloaded so the counter sees its socket from the first frame. */
export async function recordSends(page: Page): Promise<() => Promise<string[]>> {
  await page.addInitScript(() => {
    const w = globalThis as unknown as { __sent: string[] };
    w.__sent = [];
    const send = WebSocket.prototype.send;
    WebSocket.prototype.send = function (this: WebSocket, data: unknown) {
      try { w.__sent.push(String(data)); } catch { /* not text */ }
      return send.call(this, data as never);
    };
  });
  await page.reload();
  return () => page.evaluate(() => (globalThis as unknown as { __sent: string[] }).__sent);
}

/** how many messages sent so far carry this type ("transport.jump") */
export function sendsOf(sent: string[], type: string): number {
  return sent.filter((f) => f.includes('"' + type + '"')).length;
}

/** the page does not scroll and does not run past the window sideways */
export async function noPageScroll(page: Page, why: string): Promise<void> {
  const m = await page.evaluate(() => {
    const el = document.documentElement;
    return { sw: el.scrollWidth, iw: window.innerWidth, sh: el.scrollHeight, ih: window.innerHeight };
  });
  expect(m.sw, why + ": the page is wider than the window (" + m.sw + " > " + m.iw + ")").toBeLessThanOrEqual(m.iw);
  expect(m.sh, why + ": the page scrolls down (" + m.sh + " > " + m.ih + ")").toBeLessThanOrEqual(m.ih);
}
