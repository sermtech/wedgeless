// The phones (/): the user stories of docs/research/16-user-stories.md, sections 2 (L1-L7, the leader), 3 (M1-M6, a
// musician) and the desk-and-phone ones of section 4 (S1, S3). Chromium at 390x844, mouse events, the real server on
// the plain HTTP door.
import { expect, test } from "./support/fixtures";
import { env } from "./support/fixtures";
import { ensureSong, goTo } from "./support/desk";
import { loadSetlist, saveTwoSongSetlist, stopIfPlaying } from "./support/sunday";
import { becomeLeader, deskWindow, dragFader, faderValue, healthChip, join, pick, prepareBand } from "./support/phone";

test.beforeAll(async ({ browser }) => {
  await prepareBand(browser);
});

test("M1 join: wrong password refused in words, the right one starts the sound, and the phone stays connected", async ({ page }) => {
  let closes = 0;
  page.on("websocket", (ws) => { if (ws.url().endsWith("/ws")) ws.on("close", () => closes++); });
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Who are you?" })).toBeVisible();
  await expect(page.getByText("Pick your name first.")).toBeVisible();
  await pick(page, "Ben").click();
  await page.getByLabel("Band password").fill("wrong-word-00");
  await page.getByRole("button", { name: "Start listening" }).click();
  await expect(page.getByRole("alert")).toContainText("band password is not right");
  await page.getByLabel("Band password").fill(env.password);
  await page.getByRole("button", { name: "Start listening" }).click();

  const chip = healthChip(page);
  await expect(chip).toBeVisible();
  // stats only exist once packets are played: the chip leaves "Waiting" and shows the delay; the sheet names the audio path
  await expect(chip).not.toContainText("Waiting", { timeout: 15_000 });
  await expect(chip).toContainText(/\d+ ms/);
  await chip.click();
  const sheet = page.getByRole("dialog", { name: "Connection" });
  await expect(sheet.getByText("Round trip")).toBeVisible(); // the numbers are there at once, not after the next tick
  await expect(sheet.getByText("Buffer")).toBeVisible();
  await expect(sheet.locator(".srow", { hasText: "Audio" })).toContainText("Fast");
  await page.getByRole("button", { name: "Close" }).click();
  // the engine used to refuse a browser's pings and drop the phone every 6 s (sound restarted from the safe level)
  await page.waitForTimeout(7500);
  expect(closes, "the phone's control socket closed while listening").toBe(0);
  await expect(page.getByText("Lost the server")).toHaveCount(0);
  await expect(page.getByText("Reconnecting")).toHaveCount(0);
});

test("M2 the mix: the engineer's names in groups, levels in plain words, Volume goes to full and back", async ({ page }) => {
  await join(page, "Ben");
  // the desk's channel names, grouped by kind; nothing unnamed
  await expect(page.getByRole("region", { name: "Click and guide" })).toContainText("Click");
  await expect(page.getByRole("region", { name: "Drums" })).toContainText("Kick");
  await expect(page.getByRole("region", { name: "Vocals" })).toContainText("Ana vocal");
  await expect(page.getByRole("region", { name: "Tracks" })).toContainText("Bass");
  await expect(page.getByText(/^(Ch|Input) \d+$/)).toHaveCount(0);
  // a new mix sits at the normal level and says so (it used to read "Loud" everywhere)
  await expect(page.getByRole("slider", { name: "Kick level" })).toHaveAttribute("aria-valuetext", "Medium");

  await dragFader(page, "Volume", -120);
  await expect.poll(() => faderValue(page, "Volume")).toBeLessThan(90);
  await dragFader(page, "Volume", 600);
  await expect.poll(() => faderValue(page, "Volume")).toBe(100); // all the way up is 0 dB, not the limiter ceiling
  await expect(page.getByRole("slider", { name: "Volume" })).toHaveAttribute("aria-valuetext", "Full");
});

test("M2 a fader drag keeps the finger: rows do not reorder, the page does not jump, a tap does not move the level", async ({ page }) => {
  await join(page, "Ben");
  const scroll = page.locator(".scroll").first();
  const label = "Ana vocal level";
  await page.getByRole("slider", { name: label }).scrollIntoViewIfNeeded();
  const top = await scroll.evaluate((el) => el.scrollTop);
  const v0 = await faderValue(page, label);
  await dragFader(page, label, 0); // a tap on the thumb
  expect(await faderValue(page, label)).toBe(v0);
  await dragFader(page, label, -60);
  await expect.poll(() => faderValue(page, label)).toBeLessThan(v0);
  const v1 = await faderValue(page, label);
  await dragFader(page, label, -30);
  await expect.poll(() => faderValue(page, label)).toBeLessThan(v1); // the second drag still works
  expect(await scroll.evaluate((el) => el.scrollTop)).toBeGreaterThanOrEqual(top - 1);
  await page.getByRole("button", { name: "Mute Ana vocal" }).click();
  await expect(page.getByRole("button", { name: "Mute Ana vocal" })).toHaveAttribute("aria-pressed", "true");
  await page.getByRole("button", { name: "Engineer's mix" }).click(); // back to the engineer's levels
  await expect.poll(() => faderValue(page, label)).toBe(v0);
  await expect(page.getByRole("button", { name: "Mute Ana vocal" })).toHaveAttribute("aria-pressed", "false");
});

test("M3 More me: says what to do first, then This is me marks the sound and More me raises it", async ({ page }) => {
  await join(page, "Ben");
  await page.getByRole("button", { name: "Engineer's mix" }).click();
  await expect(page.getByText("First tell us which sound is yours")).toBeVisible();
  await page.getByRole("button", { name: /^Kick/ }).click();
  await page.getByRole("switch", { name: "This is me" }).click();
  await expect(page.getByRole("region", { name: "Drums" }).locator(".metag")).toBeVisible();
  await expect(page.getByText("More me raises your own sound")).toBeVisible();
  const me = await faderValue(page, "Kick level");
  const other = await faderValue(page, "Ana vocal level");
  await page.getByRole("button", { name: "More me" }).click();
  await expect.poll(() => faderValue(page, "Kick level")).toBeGreaterThan(me);
  await expect.poll(() => faderValue(page, "Ana vocal level")).toBeLessThan(other);
  await page.getByRole("button", { name: "Less me" }).click();
  await expect.poll(() => faderValue(page, "Kick level")).toBe(me);
  await expect(page.getByRole("alert")).toHaveCount(0);
  await page.getByRole("switch", { name: "This is me" }).click(); // leave the mix as it was
});

test("M4 M6 lock ignores touches until the lock is held; Stop listening returns to the join screen", async ({ page }) => {
  await join(page, "Ben");
  await page.getByRole("button", { name: "Lock the screen" }).click();
  await expect(page.getByText("Screen locked. Hold the lock button to unlock.")).toBeVisible();
  const v0 = await faderValue(page, "Kick level");
  await dragFader(page, "Kick level", -80);
  expect(await faderValue(page, "Kick level")).toBe(v0);
  const unlock = page.getByRole("button", { name: "Hold to unlock" });
  await unlock.click(); // a short press stays locked
  await expect(unlock).toBeVisible();
  const b = (await unlock.boundingBox())!;
  await page.mouse.move(b.x + b.width / 2, b.y + b.height / 2);
  await page.mouse.down();
  await page.waitForTimeout(900);
  await page.mouse.up();
  await expect(page.getByRole("button", { name: "Lock the screen" })).toBeVisible();

  await page.getByRole("button", { name: "Settings" }).click();
  await page.getByRole("button", { name: "Stop listening" }).click();
  await expect(page.getByRole("button", { name: "Start listening" })).toBeVisible();
});

// the plain HTTP door on the LAN address has no AudioWorklet: the ScriptProcessor path ("basic audio")
test("M1 basic audio: a phone on the plain door stays on Balanced, its buffer adapts, and nothing is clipped at 360 px", async ({ page }) => {
  test.setTimeout(70_000);
  await page.setViewportSize({ width: 360, height: 780 });
  await join(page, "Ben", env.lanBase);
  const chip = healthChip(page);
  await expect(chip).not.toContainText("Waiting", { timeout: 15_000 });
  // one line of chips, nothing wider than the screen
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(360);
  expect((await chip.boundingBox())!.height).toBeLessThanOrEqual(48);
  await page.getByRole("button", { name: "Settings" }).click();
  await expect(page.getByRole("radio", { name: "Balanced" })).toHaveAttribute("aria-checked", "true");
  await page.getByRole("button", { name: "Close" }).click();
  await chip.click();
  const sheet = page.getByRole("dialog", { name: "Connection" });
  await expect(sheet.locator(".srow", { hasText: "Audio" })).toContainText("Basic");
  // the buffer adapts: once it has watched the stream for 20 s it aims below the 40 ms it starts with, or, where a gap
  // made it drop out, above it; it does not stay on the fixed number
  const aims = async () => Number(/aims for (\d+)/.exec(await sheet.locator(".srow", { hasText: "Buffer" }).innerText())?.[1]);
  await expect.poll(aims, { timeout: 35_000 }).not.toBe(40);
  // a new phone tries the smallest audio block first (two late blocks make it grow) and may meet one gap it had not seen
  expect(Number(/\d+/.exec(await sheet.locator(".srow", { hasText: "Dropouts" }).locator(".val").innerText())?.[0])).toBeLessThanOrEqual(3);
});

// on the LAN address: 127.0.0.1 is trusted as the engineer, so only a phone-like origin must type the PIN
test("L1-L6 M5 leader: PIN, sections wait for Play, count-in, jump, loop, stop, last song, the Next sheet and kinds of row; a reload rejoins without a password", async ({ page }) => {
  test.setTimeout(60_000);
  await join(page, "Ana", env.lanBase);
  await becomeLeader(page);
  const play = page.getByRole("button", { name: "Play", exact: true });
  await expect(play).toBeVisible();
  await expect(page.getByText(/^Stopped/)).toBeVisible();
  await expect(page.getByText("240 bpm")).toBeVisible();
  const second = page.locator(".lsec button").nth(1);
  await expect(second).toHaveAttribute("aria-disabled", "true"); // stopped: a section tap cannot jump, and the screen says why
  await expect(page.getByText("Play the song, then a tap jumps there at the next bar.")).toBeVisible();
  await expect(page.getByRole("button", { name: /last song/ })).toHaveAttribute("aria-disabled", "true");

  await play.click();
  await expect(page.getByText(/^(Counting in|Playing)/).first()).toBeVisible();
  await expect(page.getByText(/^Playing/)).toBeVisible({ timeout: 15_000 });
  // the sticky bar's Next is a sheet, not a jump: the next song, a hold to go now, another song to choose
  // (this setlist has one song, so it is off, with the reason; the sheet's own story is L8 below)
  await expect(page.getByRole("button", { name: /last song/ })).toHaveAttribute("aria-disabled", "true");
  // More: each setlist row says what waits after it, the house mute has its words, and the pad has its controls
  await page.getByRole("button", { name: "More" }).click();
  const more = page.getByRole("dialog", { name: "More" });
  await expect(more.getByText(/^(Waits|Plays on|Crossfades \d+ s|Overlaps \d+ s|Click goes on)$/).first()).toBeVisible();
  await expect(more.getByRole("button", { name: /^House mute / }).first(), "the house mute has no word").toContainText("House mute");
  await expect(more.getByRole("group", { name: "Pad" }), "More holds no pad").toBeVisible();
  await expect(more.getByRole("switch", { name: "Pad on or off" })).toHaveAttribute("aria-checked", "false");
  await more.getByRole("button", { name: "Close" }).click();
  await second.click();
  await expect(second).toHaveAttribute("aria-current", "true", { timeout: 10_000 });
  // one repeat control: the bar button opens the three modes
  await page.getByRole("button", { name: /^Repeat/ }).click();
  const repeat = page.getByRole("dialog", { name: "At the end of this section" });
  await repeat.getByRole("radio", { name: /Keep repeating/ }).click();
  await expect(page.getByText(/^Looping/)).toBeVisible();
  await expect(page.getByRole("button", { name: /^Repeating - pass/ })).toBeVisible();
  await page.getByRole("button", { name: /^Repeating - pass/ }).click();
  await page.getByRole("dialog", { name: "At the end of this section" }).getByRole("radio", { name: /Go on/ }).click();
  await expect(page.getByText(/^Playing/)).toBeVisible();
  // the three endings wait in Stop..., never beside what is pressed often
  await page.getByRole("button", { name: "Stop..." }).click();
  await page.getByRole("dialog", { name: "Stop" }).getByRole("button", { name: "Stop now" }).click();
  await expect(page.getByText(/^Stopped/)).toBeVisible();
  await page.getByRole("tab", { name: "My mix" }).click();
  await expect(page.getByRole("button", { name: "Lock the screen" })).toBeVisible();

  // reload: the phone remembers the band password and the leader role; its own seat is not "on another phone"
  await page.reload();
  await expect(pick(page, "Ana")).toBeVisible();
  await expect(page.getByLabel("Band password")).toHaveCount(0);
  await expect(pick(page, "Ana")).not.toContainText("Listening on another phone");
  await pick(page, "Ana").click();
  await page.getByRole("button", { name: "Start listening" }).click();
  await expect(healthChip(page)).toBeVisible();
  await expect(page.getByRole("tab", { name: "Leader" })).toBeVisible();
});

test("L8 the leader's Next is a sheet, and a 500 ms hold on Go now crossfades to the next song", async ({ page, browser }) => {
  test.setTimeout(90_000);
  const { ctx, desk } = await deskWindow(browser);
  await saveTwoSongSetlist(desk, "Two for the leader", await ensureSong(desk));
  await loadSetlist(desk, "Two for the leader");
  await join(page, "Ana", env.lanBase);
  await becomeLeader(page);
  await page.getByRole("button", { name: "Play", exact: true }).click();
  await expect(page.getByText(/^Playing/)).toBeVisible({ timeout: 15_000 });
  const next = page.getByRole("button", { name: /^Next: / });
  const title = (await next.innerText()).replace(/^Next: /, "").trim();
  await next.click();
  const sheet = page.getByRole("dialog", { name: "Next song" });
  await expect(sheet.getByText(title, { exact: true })).toBeVisible();
  // a tap on Go now does nothing: it is a hold, filled as the screen's unlock ring fills
  const go = sheet.getByRole("button", { name: "Go now" });
  await go.click();
  await expect(sheet, "a tap on Go now went at once").toBeVisible();
  const box = (await go.boundingBox())!;
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  // the queue strip says what waits, with Cancel, then the now card counts the crossfade down. The entry lives until the
  // next bar line (1 s at 240 bpm): the hold starts with a bar, so it ends in the middle of one
  const state = page.locator(".lstate");
  await page.waitForFunction((was) => document.querySelector(".lstate")?.textContent !== was, await state.textContent());
  const waits = page.getByText(/^Crossfade to /).waitFor({ timeout: 4000 });
  await page.mouse.down();
  await page.waitForTimeout(700);
  await page.mouse.up();
  await waits; // "the queue strip does not say the crossfade waits" when this times out
  await expect(page.getByText(/^(Crossfading to|Overlapping with) /), "the now card does not name the crossfade").toBeVisible({ timeout: 10_000 });
  await ctx.close();
});

test("L7 S5 stage lock: the leader's phone says so and Play is refused in words; the desk still plays", async ({ page, browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await stopIfPlaying(desk); // L8 leaves its crossfade running: this story needs a stopped transport to offer Play
  await join(page, "Ana", env.lanBase);
  await becomeLeader(page);
  await goTo(desk, "Safety");
  await desk.getByRole("button", { name: "Stage lock is off" }).click();
  await expect(page.getByText("The engineer has locked stage control. Your buttons will not work until it is unlocked.")).toBeVisible();
  await page.getByRole("button", { name: "Play", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("The engineer has locked stage control.");
  await expect(page.getByText(/^Stopped/)).toBeVisible();
  // the desk is never locked out
  await desk.getByRole("button", { name: "Play the song" }).click();
  await expect(page.getByText(/^(Counting in|Playing)/).first()).toBeVisible();
  await desk.getByRole("button", { name: "Stop at the bar" }).click(); // it stops at the end of the bar
  await expect(desk.getByRole("button", { name: "Play the song" })).toBeVisible();
  await desk.getByRole("button", { name: "Stage is locked" }).click();
  await expect(page.getByText("The engineer has locked stage control. Your buttons will not work until it is unlocked.")).toHaveCount(0);
  await ctx.close();
});

test("S1 S3 the desk sees the phone listening, a desk fader move reaches the phone, and Fade all ears tells the phone", async ({ page, browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await join(page, "Ben");
  await goTo(desk, "Musicians");
  const card = desk.getByRole("article", { name: "Ben" });
  await expect(card).toContainText("Listening");
  await expect(card.getByText("Delay")).toBeVisible();
  await expect(desk.getByRole("banner")).toContainText(/[1-9] of \d listening/);
  // "more me" from the desk: Edit mix opens Ben's console; the phone's fader follows the desk's
  await card.getByRole("button", { name: "Edit mix" }).click();
  await expect(desk.getByRole("group", { name: "Musician" }).getByRole("button", { name: /Ben/ })).toHaveAttribute("aria-pressed", "true");
  const before = await faderValue(page, "Ana vocal level");
  const deskFader = desk.locator('[data-strip="2"]').locator('[data-testid^="fader:"]');
  await deskFader.focus();
  for (let i = 0; i < 4; i++) await desk.keyboard.press("ArrowUp");
  await expect.poll(() => faderValue(page, "Ana vocal level")).toBeGreaterThan(before);
  for (let i = 0; i < 4; i++) await desk.keyboard.press("ArrowDown");
  await expect.poll(() => faderValue(page, "Ana vocal level")).toBe(before);

  await desk.getByTestId("panic").click();
  await expect(page.getByText("The engineer has faded everyone's sound. It comes back when the engineer brings it back.")).toBeVisible();
  await desk.getByTestId("panic").click();
  await expect(page.getByText("The engineer has faded everyone's sound. It comes back when the engineer brings it back.")).toHaveCount(0);
  await ctx.close();
});
