// Helpers for the Sunday stories (docs/research/17-sunday-stories.md, wave 1): the desk's top strip, setlists of more
// than one song, and the counts those stories measure. Added for sunday.spec.ts; the older helpers are untouched.
import type { Locator, Page } from "@playwright/test";
import { expect } from "@playwright/test";
import { backToLive, goTo, openPlan } from "./desk";

/** the strip under the top bar, on every desk page */
export function strip(desk: Page) {
  return desk.getByRole("group", { name: "Playback now" });
}

/** the title that strip names for the song the setlist has ready */
export async function stripTitle(desk: Page): Promise<string> {
  const wave = desk.getByRole("group", { name: /^Waveform of / });
  await expect(wave).toBeVisible();
  return ((await wave.getAttribute("aria-label")) ?? "").replace(/^Waveform of /, "").trim();
}

/** loads a saved setlist from its first song, whatever song or page the desk was left on */
export async function loadSetlist(desk: Page, name: string): Promise<void> {
  await stopIfPlaying(desk); // the engine will not swap a setlist under a running song
  await goTo(desk, "Playback");
  const lists = await openPlan(desk);
  const load = lists.getByRole("button", { name: "Load " + name, exact: true });
  if ((await load.count()) > 0) await load.click();
  else await lists.getByRole("button", { name: "Back to song 1", exact: true }).click();
  await backToLive(desk);
  await expect(desk.getByRole("region", { name: "Setlist now" })).toContainText(name);
}

/** the transport is stopped (a previous story may have left the song running: the engine's transport is one) */
export async function stopIfPlaying(desk: Page): Promise<void> {
  const stop = desk.getByRole("button", { name: "Stop at the bar" });
  if ((await stop.count()) > 0) await stop.click(); // it stops at the end of the bar
  await expect(desk.getByRole("button", { name: "Play the song" })).toBeVisible();
}

/** plays the ready song from the strip under the top bar, and waits until it runs */
export async function playFromStrip(desk: Page): Promise<void> {
  await stopIfPlaying(desk);
  await desk.getByRole("button", { name: "Play the song" }).click();
  await expect(strip(desk)).toContainText("Playing", { timeout: 15_000 });
}

/** a setlist with the same song twice (2 bar count-ins), saved and loaded: the shortest real "next song" story */
export async function saveTwoSongSetlist(desk: Page, name: string, title: string): Promise<void> {
  await goTo(desk, "Playback");
  const lists = await openPlan(desk);
  await lists.getByRole("button", { name: "New setlist" }).click();
  await lists.getByLabel("Name").fill(name);
  await lists.getByRole("button", { name: "Add song", exact: true }).click();
  const picker = lists.getByRole("region", { name: "Add a song" });
  const add = picker.getByRole("button", { name: "Add " + title, exact: true });
  await add.click();
  await add.click();
  await picker.getByRole("button", { name: "Close" }).click();
  await expect(lists.getByLabel("Song 2")).toBeVisible();
  await lists.getByLabel("Count-in 1").selectOption({ label: "2 bars count-in" });
  await lists.getByLabel("Count-in 2").selectOption({ label: "2 bars count-in" });
  await lists.getByRole("button", { name: "Save setlist" }).click();
  await expect(lists.getByRole("button", { name, exact: true })).toBeVisible();
  await loadSetlist(desk, name);
}

/** how many phones the desk's header counts as listening (-1 when the chip says nothing) */
export async function listeningCount(desk: Page): Promise<number> {
  const m = /(\d+) of (\d+) listening/.exec(await desk.getByRole("banner").innerText());
  return m ? Number(m[1]) : -1;
}

/** the bar the strip under the top bar names for the playhead (null when it names none) */
export async function playheadBar(desk: Page): Promise<number | null> {
  const m = /, bar (\d+)/.exec(await strip(desk).innerText());
  return m ? Number(m[1]) : null;
}

/** seconds of a clock the strip shows ("0:20" is 20) */
export function seconds(clock: string): number {
  const [m, s] = clock.split(":");
  return Number(m ?? 0) * 60 + Number(s ?? 0);
}

/** the desk's top bar (the header holding the title, the listening count and Fade all ears) */
export function topBar(desk: Page) {
  return desk.getByRole("banner");
}

/** the control that opens "Message the band", in the desk's top bar or on the leader's phone (wave 3) */
export function messageButton(scope: Page | Locator) {
  return scope.getByRole("button", { name: "Message the band", exact: true });
}

/** the dialog it opens on the desk or on a leader's phone: "To", the ready-made texts, "Your message", "Send" */
export function messageDialog(page: Page) {
  return page.getByRole("dialog", { name: "Message the band" });
}

/** sends one ready-made text from an open message dialog: pick the recipient, press the text, check the box, Send */
export async function sendMessage(page: Page, to: string, text: string): Promise<void> {
  const dialog = messageDialog(page);
  await expect(dialog).toBeVisible();
  await dialog.getByLabel("To").selectOption({ label: to });
  await dialog.getByRole("button", { name: text, exact: true }).click();
  const box = dialog.getByLabel("Your message");
  await expect(box, "the ready-made text did not go into the message box").toHaveValue(text);
  await dialog.getByRole("button", { name: "Send", exact: true }).click();
}

/** the status element over a phone's screen that carries `text` (a message to the band, or a sound gap) */
export function overScreen(page: Page, text: string) {
  return page.getByRole("status").filter({ hasText: text });
}

/** the bars the song editor's heading names for the whole song ("(12 bars at 120 bpm)" is 12) */
export async function songBars(editor: Locator): Promise<number> {
  return Number(/\((\d+) bars at/.exec(await editor.innerText())?.[1] ?? NaN);
}

/** the bars the song editor's section rows show in one field ("Start bar 1", "End bar 1", ...), in row order */
export async function barFields(editor: Locator, which: "Start" | "End"): Promise<number[]> {
  const boxes = editor.getByLabel(new RegExp("^" + which + " bar \\d+$"));
  const out: number[] = [];
  for (let i = 0; i < (await boxes.count()); i++) out.push(Number(await boxes.nth(i).inputValue()));
  return out;
}

/** a rectangle in the window's coordinates */
export interface Box { x: number; y: number; width: number; height: number }

/** true when `inner` lies fully inside `outer` (half a pixel of rounding either way) */
export function liesInside(inner: Box | null, outer: Box): boolean {
  if (!inner) return false;
  return inner.x >= outer.x - 0.5 && inner.y >= outer.y - 0.5 &&
    inner.x + inner.width <= outer.x + outer.width + 0.5 && inner.y + inner.height <= outer.y + outer.height + 0.5;
}

/** the part of a box the window shows: the box cut by the window's edges */
export function visiblePart(page: Page, box: Box): Box {
  const v = page.viewportSize()!;
  const x = Math.max(box.x, 0);
  const y = Math.max(box.y, 0);
  return { x, y, width: Math.max(0, Math.min(box.x + box.width, v.width) - x), height: Math.max(0, Math.min(box.y + box.height, v.height) - y) };
}

/** true when the element lies fully inside the window, no part of it past an edge */
export async function insideWindow(page: Page, locator: Locator): Promise<boolean> {
  const v = page.viewportSize()!;
  return liesInside(await locator.boundingBox(), { x: 0, y: 0, width: v.width, height: v.height });
}

/** the box of the container an element scrolls inside: the nearest ancestor whose scrollbar can move */
export async function scrollBox(locator: Locator): Promise<Box> {
  const box = await locator.evaluate((el) => {
    let n = el.parentElement;
    while (n) {
      const o = getComputedStyle(n);
      if (/(auto|scroll)/.test(o.overflowY) && n.scrollHeight > n.clientHeight) {
        const r = n.getBoundingClientRect();
        return { x: r.x, y: r.y, width: r.width, height: r.height };
      }
      n = n.parentElement;
    }
    return null;
  });
  if (!box) throw new Error("nothing above " + (await locator.getAttribute("aria-label")) + " scrolls: it has no scrolling container");
  return box;
}

/** scrolls the console's strip row to its far right end (the row that holds the "Desk channels" strips) */
export async function scrollStripsToEnd(desk: Page): Promise<void> {
  await desk.getByRole("region", { name: "Desk channels", exact: true }).evaluate((el) => {
    let n: HTMLElement | null = el.parentElement;
    while (n) {
      if (/(auto|scroll)/.test(getComputedStyle(n).overflowX)) { n.scrollLeft = n.scrollWidth; return; }
      n = n.parentElement;
    }
    throw new Error("the strips do not scroll sideways");
  });
}

/** the Routing page's output number of the first row whose next output carries nothing and is on the device */
export async function freeNeighbourOutput(desk: Page): Promise<number> {
  const devOut = Number(/(\d+) outputs?/.exec(await desk.getByText(/^This device has \d+ outputs?\.$/).innerText())?.[1] ?? 0);
  const nums = desk.getByRole("spinbutton", { name: /^Output number / });
  const outs: number[] = [];
  for (let i = 0; i < (await nums.count()); i++) outs.push(Number(await nums.nth(i).inputValue()));
  const used = new Set<number>();
  for (const out of outs) {
    used.add(out);
    if (await desk.getByRole("checkbox", { name: "Stereo output " + out, exact: true }).isChecked()) used.add(out + 1);
  }
  const out = outs.find((n) => n + 1 <= devOut && !used.has(n + 1));
  if (out === undefined) throw new Error("no output on this device has a free neighbour: " + outs.join(", "));
  return out;
}
