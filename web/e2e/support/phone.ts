// Phone helpers (390x844 page on the plain HTTP door).
import type { Browser, BrowserContext, Page } from "@playwright/test";
import { expect } from "@playwright/test";
import { backToLive, ensureChannels, ensureMusician, ensureSetlist, ensureSong, goTo, openDesk, openPlan, setLeaderPin } from "./desk";
import { env } from "./fixtures";

export const LEADER_PIN = "135790";
export const SETLIST = "Sunday";

/** the engineer's desk in its own window (1280x720), for the stories that need both a phone and the desk */
export async function deskWindow(browser: Browser): Promise<{ ctx: BrowserContext; desk: Page }> {
  const ctx = await browser.newContext({ baseURL: env.base, viewport: { width: 1280, height: 720 } });
  const desk = await ctx.newPage();
  await openDesk(desk);
  return { ctx, desk };
}

/** the band the phone stories need, made through the desk: named channels, Ben (musician), Ana (leader, PIN), a saved song and a loaded setlist */
export async function prepareBand(browser: Browser): Promise<void> {
  const { ctx, desk } = await deskWindow(browser);
  await ensureMusician(desk, "Ben");
  await ensureMusician(desk, "Ana", "leader");
  await ensureChannels(desk);
  await setLeaderPin(desk, LEADER_PIN);
  const song = await ensureSong(desk);
  await ensureSetlist(desk, SETLIST, song);
  await (await openPlan(desk)).getByRole("button", { name: "Load " + SETLIST }).click();
  await backToLive(desk);
  await goTo(desk, "Safety"); // a desk test may have left the stage locked
  const locked = desk.getByRole("button", { name: "Stage is locked" });
  if (await locked.count()) await locked.click();
  await ctx.close();
}

export function healthChip(page: Page) {
  return page.locator("button.chip");
}

export function pick(page: Page, name: string) {
  return page.getByRole("radio", { name: new RegExp(name) });
}

/** opens the phone page (base: another origin, e.g. the LAN address; path: the page and its query), picks a name and
 * taps Start listening (types the band password only when it is asked) */
export async function join(page: Page, name: string, base = "", path = "/"): Promise<void> {
  await page.goto(base + path);
  await pick(page, name).click();
  const password = page.getByLabel("Band password");
  if (await password.isVisible()) await password.fill(env.password);
  await page.getByRole("button", { name: "Start listening" }).click();
  await expect(healthChip(page)).toBeVisible();
}

/** a horizontal drag on a phone fader, from its thumb */
export async function dragFader(page: Page, label: string, dx: number): Promise<void> {
  const fader = page.getByRole("slider", { name: label });
  await fader.scrollIntoViewIfNeeded();
  const b = (await fader.boundingBox())!;
  const x = b.x + b.width / 2;
  const y = b.y + b.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + dx, y, { steps: 8 });
  await page.mouse.up();
}

/** the 0..100 position of a phone fader */
export async function faderValue(page: Page, label: string): Promise<number> {
  return Number(await page.getByRole("slider", { name: label }).getAttribute("aria-valuenow"));
}

/** unlocks the leader controls with the PIN and opens the Leader tab */
export async function becomeLeader(page: Page): Promise<void> {
  if ((await page.getByRole("tab", { name: "Leader" }).count()) === 0) {
    await page.getByRole("button", { name: "Leader controls" }).click();
    await page.getByLabel("PIN from the engineer").fill(LEADER_PIN);
    await page.getByRole("button", { name: "Unlock leader controls" }).click();
  }
  await page.getByRole("tab", { name: "Leader" }).click(); // a real click: nothing may cover the tab row
}
