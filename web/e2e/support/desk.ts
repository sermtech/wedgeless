// Engineer-page helpers. Every step goes through the visible UI (roles and labels), so they double as the spec of the flows.
import type { Page } from "@playwright/test";
import { expect } from "@playwright/test";
import { env } from "./fixtures";

export async function openDesk(page: Page): Promise<void> {
  await page.goto("/desk");
  await expect(page.getByRole("navigation", { name: "Pages" })).toBeVisible();
}

export async function goTo(page: Page, label: string): Promise<void> {
  await page.getByRole("navigation", { name: "Pages" }).getByRole("button", { name: label, exact: true }).click();
  await expect(page.getByRole("heading", { level: 1, name: label })).toBeVisible();
}

/** the Get ready row of one setup step ("device", "names", "routing", "musicians", "songs", "setlist", "soundcheck") */
export function step(page: Page, id: string) {
  return page.locator('[data-step="' + id + '"]');
}

export async function addMusician(page: Page, name: string, role: "musician" | "leader" = "musician"): Promise<void> {
  await goTo(page, "Musicians");
  const form = page.getByRole("form", { name: "Add musician" });
  await form.getByLabel("Name").fill(name);
  await form.getByLabel("Role").selectOption(role);
  await form.getByRole("button", { name: "Add musician" }).click();
  await expect(page.getByRole("article", { name })).toBeVisible();
}

export async function ensureMusician(page: Page, name: string, role: "musician" | "leader" = "musician"): Promise<void> {
  await goTo(page, "Musicians");
  if ((await page.getByRole("article", { name }).count()) === 0) await addMusician(page, name, role);
}

export async function setLeaderPin(page: Page, pin: string): Promise<void> {
  await goTo(page, "Musicians");
  const pins = page.getByRole("region", { name: "PINs" });
  await pins.getByLabel("Leader PIN").fill(pin);
  await pins.getByRole("button", { name: "Save PINs" }).click();
  await expect(pins.getByRole("status")).toContainText("PINs saved");
}

/** names three desk channels (the third a stereo pair) and removes the unnamed ones, so every mix lists only real channels */
export async function ensureChannels(page: Page): Promise<void> {
  await goTo(page, "Inputs");
  const rows = page.getByRole("table", { name: "Channels" }).locator("tbody tr");
  if ((await rows.count()) === 3 && (await page.getByLabel("Name of input 1", { exact: true }).inputValue()) === "Kick") return;
  const name = async (n: number, text: string, role: string) => {
    const box = page.getByLabel("Name of input " + n, { exact: true });
    await box.fill(text);
    await box.press("Enter");
    await expect(page.getByLabel("Name of input " + n, { exact: true })).toHaveValue(text);
    await page.getByLabel("Role of input " + n, { exact: true }).selectOption(role);
    await expect(page.getByLabel("Role of input " + n, { exact: true })).toHaveValue(role);
  };
  await name(1, "Kick", "drums");
  await name(2, "Ana vocal", "vocals");
  await name(3, "Keys", "keys");
  const stereo = page.getByLabel("Stereo input 3", { exact: true });
  if (!(await stereo.isChecked())) await stereo.click(); // the engine answers, then the box shows it
  await expect(stereo).toBeChecked();
  await expect(page.getByLabel("Name of input 4", { exact: true })).toHaveCount(0); // channel 4 is the pair's right side now
  await page.getByRole("button", { name: /^Remove the \d+ unnamed channels$/ }).click();
  await expect(rows).toHaveCount(3);
}

/** the folder the generated song folder sits in: the tests make it an import folder */
export const importRoot = () => env.songFolder.slice(0, env.songFolder.lastIndexOf("/"));
/** the import root as the engine shows it: saved in canonical form, with the system's separators (CORE-API 11, 2026-11-27 fix wave) */
export const shownRoot = () => (process.platform === "win32" ? importRoot().replace(/\//g, "\\") : importRoot());

/** makes the generated song's parent folder one of the folders the engine may import from (the engineer's setting) */
export async function ensureImportRoot(page: Page): Promise<void> {
  await goTo(page, "Library");
  const roots = page.getByRole("group", { name: "Import folders" });
  if (!(await roots.isVisible())) await page.getByText("Folders you can import from").click();
  if ((await roots.getByText(shownRoot(), { exact: true }).count()) === 0) {
    await roots.getByLabel("Folder to add").fill(importRoot());
    await roots.getByRole("button", { name: "Add folder" }).click();
  }
  await expect(roots.getByText(shownRoot(), { exact: true })).toBeVisible();
}

/** picks a folder of the import root in the folder browser and starts its import */
export async function importFolder(page: Page, name: string): Promise<void> {
  await ensureImportRoot(page);
  await page.getByRole("button", { name: "Choose a folder" }).click();
  const browser = page.getByRole("region", { name: "Folder browser" });
  await browser.getByRole("button", { name: "Open " + shownRoot(), exact: true }).click();
  await browser.getByRole("button", { name: "Import " + name, exact: true }).click();
}

/** imports the generated song folder from the folder browser, marks three sections and saves it; returns the song title */
export async function importAndSaveSong(page: Page): Promise<string> {
  await importFolder(page, "Wedgeless Test 240bpm");
  const editor = page.getByRole("region", { name: "Song editor" });
  await expect(editor).toBeVisible();
  await expect(page.getByTestId("review-banner")).toHaveCount(0); // every stem name was understood
  const title = await editor.getByLabel("Title").inputValue();
  for (let i = 0; i < 3; i++) await editor.getByRole("button", { name: "Add section" }).click();
  await expect(editor.getByLabel("Label 3")).toBeVisible();
  await editor.getByRole("button", { name: "Save song" }).click();
  await expect(editor).toHaveCount(0);
  return title;
}

export async function ensureSong(page: Page): Promise<string> {
  await goTo(page, "Library");
  const first = page.getByRole("region", { name: "Songs", exact: true }).locator("li:not(.empty)").first();
  if ((await first.count()) > 0) return (await first.locator("b").innerText()).trim();
  return importAndSaveSong(page);
}

/** a one-song setlist with a 2 bar count-in; the saved setlist ends up loaded */
export async function saveSetlist(page: Page, name: string, songTitle: string): Promise<void> {
  await goTo(page, "Playback");
  const lists = await openPlan(page);
  await lists.getByRole("button", { name: "New setlist" }).click();
  await lists.getByLabel("Name").fill(name);
  await lists.getByRole("button", { name: "Add song" }).click();
  await lists.getByRole("region", { name: "Add a song" }).getByRole("button", { name: "Add " + songTitle, exact: true }).click();
  await expect(lists.getByLabel("Song 1")).toHaveValue(/.+/);
  await expect(lists.getByLabel("Song 1").locator("option:checked")).toHaveText(songTitle);
  await lists.getByLabel("Count-in 1").selectOption({ label: "2 bars count-in" });
  await lists.getByRole("button", { name: "Save setlist" }).click();
  await expect(lists.getByRole("button", { name: name, exact: true })).toBeVisible();
}

/** the setlists and their editor share the Playback page's setlist pane: Plan shows them, Back to live returns */
export async function openPlan(desk: Page) {
  const plan = desk.getByRole("button", { name: "Plan", exact: true });
  if ((await plan.count()) > 0) await plan.click();
  const lists = desk.getByRole("region", { name: "Setlists" });
  await expect(lists).toBeVisible();
  return lists;
}

/** back to the songs of the loaded setlist, out of the plan */
export async function backToLive(desk: Page): Promise<void> {
  await desk.getByRole("region", { name: "Setlists" }).getByRole("button", { name: "Back to live" }).click();
  await expect(desk.getByRole("region", { name: "Setlist now" })).toBeVisible();
}

/** creates the setlist only when it is missing (saving it selects it, CORE-API section 11) */
export async function ensureSetlist(page: Page, name: string, songTitle: string): Promise<void> {
  await goTo(page, "Playback");
  await openPlan(page);
  if ((await page.getByRole("region", { name: "Setlists" }).getByRole("button", { name, exact: true }).count()) === 0) {
    await saveSetlist(page, name, songTitle);
  }
  await backToLive(page);
}

/** the transport's state word on the Playback page ("Stopped", "Counting in", "Playing", "Looping", "Vamping") */
export function transportState(page: Page) {
  return page.getByTestId("transport-state");
}
