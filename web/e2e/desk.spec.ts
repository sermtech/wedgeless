// The engineer's desk (/desk): the user stories of docs/research/16-user-stories.md, sections 1 (E1-E9, setting up)
// and 4 (S2, S4, S5, during the service), against the real server on `--device null`. One server for the file; each
// test makes what it needs, so one failure hides nothing. S1 and S3 need a phone and live in phone.spec.ts.
import { expect, test } from "./support/fixtures";
import {
  addMusician, backToLive, ensureChannels, ensureMusician, ensureSetlist, ensureSong, goTo, importAndSaveSong, importFolder, importRoot, openDesk, openPlan, saveSetlist, setLeaderPin, step, transportState,
} from "./support/desk";
import { env } from "./support/fixtures";
import { cpSync } from "node:fs";

test.beforeEach(async ({ page }) => {
  await openDesk(page);
});

test("E1 first look: Get ready says what is left, each row opens its page, and the desk stays connected", async ({ page }) => {
  let closes = 0;
  page.on("websocket", (ws) => ws.on("close", () => closes++));
  await page.reload();
  await expect(page.getByRole("heading", { level: 1, name: "Get ready" })).toBeVisible();
  await expect(step(page, "device")).toHaveAttribute("data-done", "true");
  await expect(step(page, "device")).toContainText("32 inputs, 32 outputs");
  for (const id of ["names", "musicians", "songs", "setlist"]) await expect(step(page, id)).toHaveAttribute("data-done", "false");
  await expect(page.getByRole("heading", { level: 2 })).toContainText("left to set up");
  // a browser's ping carries a fraction of a millisecond: the engine used to refuse it and drop the socket every 6 s
  await page.waitForTimeout(7500);
  expect(closes, "the desk socket closed while idle").toBe(0);
  await expect(page.getByText("Lost the engine")).toHaveCount(0);
  await step(page, "musicians").getByRole("button").click();
  await expect(page.getByRole("heading", { level: 1, name: "Musicians" })).toBeVisible();
});

test("E2 inputs: name the channels, pair a stereo one, drop the unnamed; the Mix console shows them", async ({ page }) => {
  await ensureMusician(page, "Ben");
  await ensureChannels(page);
  await expect(page.getByText("3 channels in use of 32 on the device")).toBeVisible();
  await goTo(page, "Mix");
  await expect(page.getByLabel("Channel 1 Kick")).toBeVisible();
  await expect(page.getByLabel("Channel 3 Keys")).toContainText("stereo");
  await expect(page.locator('.strips [aria-label^="Channel "]')).toHaveCount(3); // only the named channels are strips
  await goTo(page, "Get ready");
  await expect(step(page, "names")).toHaveAttribute("data-done", "true");
});

test("E3 routing: the device's outputs in plain words; click to the house asks first, Cancel leaves it, Confirm records it", async ({ page }) => {
  await goTo(page, "Routing");
  await expect(page.getByText("This device has 32 outputs.")).toBeVisible();
  const kinds = page.getByRole("combobox", { name: /^Kind of output/ });
  await expect(kinds.first()).toBeVisible();
  let out = "";
  for (let i = 0; i < (await kinds.count()); i++) {
    if ((await kinds.nth(i).inputValue()) === "house") { out = ((await kinds.nth(i).getAttribute("aria-label")) ?? "").replace("Kind of output ", ""); break; }
  }
  expect(out, "the default patch has a house output").not.toBe("");

  await page.getByRole("combobox", { name: "Source of output " + out }).selectOption("guide");
  const dialog = page.getByRole("dialog", { name: "Confirm house output" });
  await expect(dialog).toContainText("Send this to the house?");
  await expect(dialog).toContainText("Output " + out + ": Guide");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByText("confirmed for the house")).toHaveCount(0);
  await expect(page.getByRole("combobox", { name: "Source of output " + out })).not.toHaveValue("guide");

  await page.getByRole("combobox", { name: "Source of output " + out }).selectOption("guide");
  await dialog.getByRole("button", { name: "Confirm and apply" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByText("confirmed for the house")).toBeVisible();
  // every output fits the device: no refusal banner
  await expect(page.locator("[role=alert][data-code]")).toHaveCount(0);
});

test("E4 musicians: the join card shows address, QR and band password; musicians are added and the leader PIN saved", async ({ page }) => {
  await goTo(page, "Musicians");
  await expect(page.getByTestId("band-password")).toHaveText(env.password);
  await expect(page.getByTestId("join-url")).toContainText("http://");
  await expect(page.getByTestId("join-qr").locator("svg")).toBeVisible();
  await ensureMusician(page, "Ben");
  await addMusician(page, "Ana", "leader");
  const ana = page.getByRole("article", { name: "Ana" });
  await expect(ana.getByLabel("Role")).toHaveValue("leader");
  await expect(ana).toContainText("Not joined yet");
  await expect(ana).toContainText("Waiting for Ana");
  await setLeaderPin(page, "135790");
});

test("E5 E6 library: import shows progress and plain notes, sections are marked, the song is saved and opens again", async ({ page }) => {
  await goTo(page, "Library");
  await expect(page.getByRole("region", { name: "Songs", exact: true })).toContainText("No songs yet");
  // there is no path to paste: the folder is picked from the import folders, and a folder that does not exist cannot become one
  await expect(page.getByLabel("Folder or ZIP path")).toHaveCount(0);
  await page.getByText("Folders you can import from").click();
  const roots = page.getByRole("group", { name: "Import folders" });
  await roots.getByLabel("Folder to add").fill(env.songFolder + "-missing");
  await roots.getByRole("button", { name: "Add folder" }).click();
  await expect(page.locator('[role="alert"][data-code="not_found"]')).toBeVisible();
  await roots.getByLabel("Folder to add").fill("");
  // the generated song folder is outside the import folders until its parent is added: the browser lists only the library
  await page.getByRole("button", { name: "Choose a folder" }).click();
  const browser = page.getByRole("region", { name: "Folder browser" });
  await expect(browser.getByRole("listitem")).toHaveCount(1);
  await browser.getByRole("button", { name: "Close" }).click();

  // the engine pushes its progress while it converts the stems
  await importFolder(page, "Wedgeless Test 240bpm");
  await expect(page.getByRole("progressbar", { name: "Import progress" })).toBeVisible();
  await expect(page.getByTestId("import-progress")).toContainText(/Stem \d of 4: /);
  const draft = page.getByRole("region", { name: "Song editor" });
  await expect(draft).toBeVisible({ timeout: 60_000 });
  await draft.getByRole("button", { name: "Close" }).click();

  const song = await importAndSaveSong(page);
  const songs = page.getByRole("region", { name: "Songs", exact: true });
  await expect(songs).toContainText(song);
  await expect(songs).toContainText("240 bpm");
  await expect(songs).toContainText("0:20");
  await expect(songs).toContainText("3 sections");
  // stem groups are listed (the desk reads library_groups)
  await expect.soft(page.getByRole("region", { name: "Stem groups" }).getByLabel("Group drums")).toBeVisible();
  // a saved song opens again, with its roles, groups and sections, and does not create a second copy
  await songs.getByRole("button", { name: "Edit " + song }).click();
  const editor = page.getByRole("region", { name: "Song editor" });
  await expect(editor.getByRole("heading", { level: 3 })).toContainText("Edit:");
  await expect(editor.getByLabel("Group of Drums")).toHaveValue("drums");
  await expect(editor.getByRole("row", { name: /Click/ })).toContainText("ears only");
  await expect(editor.getByLabel("Label 3")).toBeVisible();
  await editor.getByLabel("Label 2").fill("Chorus");
  await editor.getByRole("button", { name: "Save song" }).click();
  await expect(editor).toHaveCount(0);
  await expect(songs.locator("li:not(.empty)")).toHaveCount(1);
  await goTo(page, "Get ready");
  await expect(step(page, "songs")).toHaveAttribute("data-done", "true");
});

test("E7 E8 playback: build a setlist, it loads; play with a count-in, jump, repeat, and stop where you choose", async ({ page }) => {
  test.setTimeout(60_000);
  const song = await ensureSong(page);
  await saveSetlist(page, "Sunday", song);
  await backToLive(page);
  const now = page.getByRole("region", { name: "Setlist now" });
  // saving selected it: the live pane names it, and Plan turns that pane into the setlists and their editor
  await expect(now).toContainText("Sunday");
  await expect(now).toContainText(song);
  const lists = await openPlan(page);
  await lists.getByRole("button", { name: "Sunday", exact: true }).click();
  await expect(lists.getByRole("heading", { name: "Edit setlist" })).toBeVisible();
  await expect(lists.getByLabel("Count-in 1")).toHaveValue("2");
  await lists.getByRole("button", { name: "Close" }).click();
  await backToLive(page);
  // one row for each library group, house level and Ears only
  const levels = page.getByRole("region", { name: "Ears and house" });
  await expect(levels.getByLabel("Drums house level")).toBeVisible();
  await expect(levels.getByLabel("Bass house level")).toBeVisible();
  await levels.getByRole("button", { name: "Drums ears only" }).click();
  await expect(levels.getByRole("button", { name: "Drums ears only" })).toHaveAttribute("aria-pressed", "true");
  await expect(levels.getByLabel("Drums house level")).toBeEnabled(); // the level is only muted, never lost
  await levels.getByRole("button", { name: "Drums ears only" }).click();

  const state = transportState(page);
  const transport = page.getByRole("region", { name: "Transport" });
  await expect(state).toHaveAttribute("data-state", "stopped");
  await expect(state).toContainText("Stopped");
  await page.getByRole("button", { name: "Play the song" }).click(); // the strip under the top bar is the only Play
  await expect(state).toHaveAttribute("data-state", "count_in");
  await expect(state).toContainText("Counting in");
  await expect(state).toHaveAttribute("data-state", "playing", { timeout: 15_000 });
  await expect(now.locator("li.now")).toContainText("Now");

  await transport.getByLabel("Jump at").selectOption("now");
  const second = ((await transport.getByRole("button", { name: /^Jump to / }).nth(1).getAttribute("aria-label")) ?? "").replace("Jump to ", "");
  await transport.getByRole("button", { name: "Jump to " + second }).click();
  await expect(transport).toContainText("Now: " + second, { timeout: 10_000 });

  // one repeat control: keep repeating, then go on. Its checked state is the engine's answer, not the click's: press
  // it and wait for the engine (`.check()` reads the box back at once and mistakes that round trip for a refusal)
  const repeats = transport.getByRole("group", { name: "At the end of this section" });
  const keep = repeats.getByRole("radio", { name: "Keep repeating" });
  await keep.click();
  await expect(keep).toBeChecked();
  await expect(state).toHaveAttribute("data-state", "looping");
  await expect(transport).toContainText("Repeating " + second);
  const goOn = repeats.getByRole("radio", { name: "Go on" });
  await goOn.click();
  await expect(goOn).toBeChecked();
  await expect(state).toHaveAttribute("data-state", "playing");

  // two more endings live in Other stops; a wrong press in the menu costs nothing
  await page.getByRole("button", { name: "Other stops" }).click();
  const menu = page.getByRole("menu", { name: "Stop choices" });
  await expect(menu.getByRole("menuitem", { name: "Stop at section end" })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(menu).toHaveCount(0);
  await expect(page.getByText("Ears are faded")).toHaveCount(0); // Esc closed the menu, it did not fade the ears
  await page.getByRole("button", { name: "Other stops" }).click();
  await menu.getByRole("menuitem", { name: "Stop now" }).click();
  await expect(state).toHaveAttribute("data-state", "stopped");
  await goTo(page, "Get ready");
  await expect(step(page, "setlist")).toHaveAttribute("data-done", "true");
});

test("E8 S2 mix console: faders, Me, mute, solo, meters that move, the inspector, the master; play and stop from the top bar", async ({ page }) => {
  test.setTimeout(60_000);
  await ensureMusician(page, "Caio"); // a musician of this test's own: the phone stories use Ben's and Ana's mixes
  await ensureChannels(page);
  const song = await ensureSong(page);
  await goTo(page, "Playback");
  const lists = await openPlan(page);
  if ((await lists.getByRole("button", { name: "Sunday", exact: true }).count()) === 0) {
    await backToLive(page);
    await saveSetlist(page, "Sunday", song); // saves it and loads it, and leaves the plan open
  } else {
    await lists.getByRole("button", { name: "Load Sunday" }).click();
  }
  await backToLive(page);
  await goTo(page, "Mix");
  await page.getByRole("group", { name: "Musician" }).getByRole("button", { name: /Caio/ }).click();
  const strip = page.locator('[data-strip="1"]');
  await expect(strip).toBeVisible();

  // fader: press, drag down, release (no element may cover the page)
  const fader = strip.locator('[data-testid^="fader:"]');
  const before = Number(await fader.getAttribute("aria-valuenow"));
  const box = (await fader.boundingBox())!;
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2 + 40, { steps: 5 });
  await page.mouse.up();
  await expect.poll(async () => Number(await fader.getAttribute("aria-valuenow"))).toBeLessThan(before);
  // words first, numbers on request
  await expect(strip.locator(".word")).not.toContainText("dB");
  await page.getByRole("button", { name: "Show numbers" }).click();
  await expect(strip.locator(".word")).toContainText("dB");
  await page.getByRole("button", { name: "Show numbers" }).click();

  const me = strip.getByRole("button", { name: "Me", exact: true });
  await me.click();
  await expect(me).toHaveAttribute("aria-pressed", "true");
  await expect(strip.locator(".meb")).toBeVisible();

  const mute = strip.getByRole("button", { name: "Mute Kick", exact: true });
  await mute.click();
  await expect(mute).toHaveAttribute("aria-pressed", "true");
  await mute.click();
  await expect(mute).toHaveAttribute("aria-pressed", "false");

  const solo = strip.getByRole("button", { name: /^Solo / });
  await solo.click();
  await expect(page.getByTestId("listening")).toContainText("Listening: Kick in Caio's mix");
  await page.getByRole("button", { name: "Clear solo" }).click();
  await expect(page.getByTestId("listening")).toHaveCount(0);

  // the inspector shows what the engine runs: a new channel's gate is off; switching it on lights the chip
  const gateChip = strip.getByRole("button", { name: /Gate settings$/ });
  await expect(gateChip).toHaveAttribute("aria-pressed", "false");
  await gateChip.click();
  const inspector = page.getByRole("complementary", { name: "Inspector" });
  await expect(inspector).toContainText("These settings apply to every phone.");
  await expect(inspector.getByLabel("Gate on")).not.toBeChecked();
  await inspector.getByLabel("Gate on").click();
  await expect(inspector.getByLabel("Gate on")).toBeChecked();
  await expect(gateChip).toHaveAttribute("aria-pressed", "true");
  await inspector.getByLabel("Gate on").click();
  await expect(gateChip).toHaveAttribute("aria-pressed", "false");
  await inspector.getByRole("tab", { name: "Cuts" }).click();
  await expect(inspector.getByRole("spinbutton", { name: "Low cut" })).toBeVisible();
  await expect(inspector.getByRole("combobox", { name: "High slope" })).toBeVisible();
  // the EQ shows its six bands and draws what they do; the engine keeps a band that is switched on
  await inspector.getByRole("tab", { name: "EQ" }).click();
  const bands = inspector.getByRole("table", { name: "EQ bands" });
  await expect(bands.getByRole("checkbox")).toHaveCount(6);
  await expect(inspector.getByTestId("eq-curve")).toHaveAttribute("aria-label", /flat, no band is on/);
  await bands.getByLabel("Band 2 on").click();
  await expect(bands.getByLabel("Band 2 on")).toBeChecked();
  await bands.getByLabel("Band 2 gain").fill("6");
  await bands.getByLabel("Band 2 gain").press("Enter");
  await expect(inspector.getByTestId("eq-curve")).toHaveAttribute("aria-label", /band 2 \+6 dB at 500 Hz/);
  await expect(strip.getByRole("button", { name: /EQ settings$/ })).toHaveAttribute("aria-pressed", "true");
  await bands.getByLabel("Band 2 type").selectOption({ label: "Cut below" });
  await expect(bands.getByLabel("Band 2 slope")).toBeVisible();
  await bands.getByLabel("Band 2 on").click();
  await expect(inspector.getByTestId("eq-curve")).toHaveAttribute("aria-label", /flat, no band is on/);
  await inspector.getByRole("tab", { name: "Comp" }).click();
  await inspector.getByText("More settings").click();
  await expect(inspector.getByRole("spinbutton", { name: "Mix" })).toBeVisible();
  await inspector.getByRole("tab", { name: "Sends" }).click();
  await expect(inspector.getByRole("spinbutton", { name: "Reverb send" })).toBeVisible();
  await inspector.getByRole("button", { name: "Close inspector" }).click();

  // the master goes up to 0 dB (the ceiling is the limiter's job, drawn on the meter)
  const master = page.locator(".strip.master").getByRole("slider", { name: "Master" });
  await expect(master).toHaveAttribute("aria-valuemax", "0");
  await page.getByRole("button", { name: /^Save as Caio's default$/ }).click();
  await expect(page.locator("[role=alert][data-code]")).toHaveCount(0);

  // sound check without leaving the console: play from the top bar, the track meters move, stop
  await page.getByRole("button", { name: "Play the song" }).click();
  const drums = page.getByLabel("Drums stem group");
  await expect.poll(async () => (await drums.locator(".meter i").first().getAttribute("style")) ?? "", { timeout: 15_000 }).not.toContain("inset(100%");
  await expect(page.getByRole("group", { name: "Playback now" })).toContainText(/Playing|Counting in/);
  // the whole-mix listen button works for a musician
  await page.getByRole("button", { name: /^Listen to .* whole mix$/ }).click();
  await expect(page.getByTestId("listening")).toContainText("Caio's whole mix");
  await page.getByRole("button", { name: "Clear solo" }).click();
  await page.getByRole("button", { name: "Stop at the bar" }).click(); // it stops at the end of the bar, so wait for it
  await expect(page.getByRole("button", { name: "Play the song" })).toBeVisible();
});

test("E9 S4 S5 safety: Fade all ears from the button and from Esc; the stage lock shows on every page", async ({ page }) => {
  const panic = page.getByTestId("panic");
  await expect(panic).toContainText("Fade all ears");
  await panic.click();
  await expect(page.getByText("Ears are faded")).toBeVisible();
  await expect(panic).toContainText("Bring ears back");
  await panic.click();
  await expect(page.getByText("Ears are faded")).toHaveCount(0);

  await page.keyboard.press("Escape");
  await expect(page.getByText("Ears are faded")).toBeVisible();
  await page.getByRole("button", { name: "Bring them back" }).click(); // the banner brings them back too
  await expect(page.getByText("Ears are faded")).toHaveCount(0);

  // an open dialog never stands between a hand and the panic
  await page.getByRole("button", { name: "Message the band" }).click();
  await expect(page.getByRole("dialog", { name: "Message the band" })).toBeVisible();
  await panic.click();
  await expect(panic).toContainText("Bring ears back");
  await panic.click();
  await expect(panic).toContainText("Fade all ears");
  await page.getByRole("dialog").getByRole("button", { name: "Done" }).click();

  await goTo(page, "Safety");
  await expect(page.getByRole("spinbutton", { name: "Ceiling" })).toHaveValue("-6");
  await page.getByRole("button", { name: "Stage lock is off" }).click();
  await expect(page.getByRole("button", { name: "Stage is locked" })).toBeVisible();
  await goTo(page, "Mix");
  await expect(page.getByRole("banner").getByRole("button", { name: /Stage locked/ })).toBeVisible();
  await goTo(page, "Playback"); // the desk is never locked out, and can unlock here too
  await page.getByRole("button", { name: /^Stage is locked/ }).click();
  await expect(page.getByRole("banner").getByRole("button", { name: /Stage locked/ })).toHaveCount(0);
});

test("E5 library: importing the same folder again updates the song; a song is deleted after a confirm, but not while it is in the loaded setlist", async ({ page }) => {
  const song = await ensureSong(page);
  const songs = page.getByRole("region", { name: "Songs", exact: true });
  await importFolder(page, "Wedgeless Test 240bpm");
  const editor = page.getByRole("region", { name: "Song editor" });
  await expect(editor.getByTestId("update-banner")).toBeVisible({ timeout: 60_000 });
  await expect(editor.getByLabel("Label 3")).toBeVisible(); // the sections marked before are kept
  await editor.getByRole("button", { name: "Save song" }).click();
  await expect(editor).toHaveCount(0);
  await expect(songs.locator("li:not(.empty)")).toHaveCount(1);
  await expect(songs).toContainText("3 sections");

  // a second song from a copy of the folder: saved, then deleted
  cpSync(env.songFolder, importRoot() + "/Delete Me 120bpm", { recursive: true });
  await importFolder(page, "Delete Me 120bpm");
  await expect(editor).toBeVisible({ timeout: 60_000 });
  await editor.getByRole("button", { name: "Save song" }).click();
  await expect(songs.locator("li:not(.empty)")).toHaveCount(2);
  await songs.getByRole("button", { name: "Delete Delete Me" }).click();
  const dialog = page.getByRole("dialog", { name: "Delete song" });
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(songs.locator("li:not(.empty)")).toHaveCount(2);
  await songs.getByRole("button", { name: "Delete Delete Me" }).click();
  await dialog.getByRole("button", { name: "Delete song" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(songs.locator("li:not(.empty)")).toHaveCount(1);

  // in the loaded setlist: refused, with the reason
  await ensureSetlist(page, "Sunday", song);
  await goTo(page, "Playback");
  await (await openPlan(page)).getByRole("button", { name: "Load Sunday", exact: true }).click();
  await backToLive(page);
  await expect(page.getByRole("region", { name: "Setlist now" })).toContainText(song);
  await goTo(page, "Library");
  await songs.getByRole("button", { name: "Delete " + song }).click();
  await dialog.getByRole("button", { name: "Delete song" }).click();
  await expect(dialog.getByRole("alert")).toContainText("is in the loaded setlist");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(songs).toContainText(song);
});
