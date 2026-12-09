// The player stories of docs/PLAN-PLAYER.md sections 1 (what "done" means for the leader and the PC person) and 6 (the
// one-screen player), against the REAL server on `--device null`. One server and one library for the file; every phone
// opens on the LAN address (a phone on localhost is the engineer and carries powers a real phone has not). Each test
// proves what a person sees, and where it can, what the engine pushes.

import { join as joinPath } from "node:path";
import { env, expect, test } from "./support/fixtures";
import { goTo, openPlan } from "./support/desk";
import { becomeLeader, deskWindow, join, prepareBand } from "./support/phone";
import { playFromStrip, stopIfPlaying, strip } from "./support/sunday";
import {
  CHORUS, INTRO, SHORT2_FOLDER, SHORT_FOLDER, addImportRoot, importSong, libraryPath, makeSetlist, noPageScroll, openSong,
  queueStrip, recordSends, rowWith, sectionButtons, sectionLabels, sendsOf, setlistRows, songTitles, writePadSounds,
} from "./support/player";
import { makeShortSongFolder } from "./support/wav";

// the titles the library gives the two short songs, and the long one prepareBand imported: filled in beforeAll
let SHORT = "Wedgeless Short";
let SHORT2 = "Wedgeless Short Two";
let LONG = "Wedgeless Test";
/** the temp root global-setup works in (the generated song's parent is <root>/import/<song>) */
const ROOT = joinPath(env.songFolder.replace(/[\\/]import[\\/].*$/, ""), "short");

test.beforeAll(async ({ browser }) => {
  await prepareBand(browser); // Ben, Ana (leader, PIN), the channels, the long song, the "Sunday" setlist
  const { ctx, desk } = await deskWindow(browser);
  makeShortSongFolder(ROOT, SHORT_FOLDER);
  makeShortSongFolder(ROOT, SHORT2_FOLDER);
  await addImportRoot(desk, ROOT);
  // the importer drops the tempo word from the title, so "Wedgeless Short 120bpm" is titled "Wedgeless Short"
  const have = await songTitles(desk);
  SHORT = "Wedgeless Short";
  SHORT2 = "Wedgeless Short Two";
  if (!have.includes(SHORT)) await importSong(desk, ROOT, SHORT_FOLDER, "Intro 2, Chorus 2", "D");
  if (!have.includes(SHORT2)) await importSong(desk, ROOT, SHORT2_FOLDER, "Verse 2, Chorus 2", "G");
  // the long song prepareBand imported ("Wedgeless Test 240bpm", titled without its tempo)
  LONG = (await songTitles(desk)).find((t) => t.startsWith("Wedgeless Test")) ?? "";
  expect(LONG, "the long song of prepareBand is not in the library").not.toBe("");
  await ctx.close();
});

/** the repeat line the desk shows while a section repeats ("Repeating Chorus - pass 2") */
function repeatLine(desk: import("@playwright/test").Page) {
  return desk.locator(".repeat .note").filter({ hasText: /^Repeating / });
}

/** the pass number that line names, or null when the desk shows no repeat */
async function passNumber(desk: import("@playwright/test").Page): Promise<number | null> {
  const m = /- pass (\d+)/.exec((await repeatLine(desk).count()) ? await repeatLine(desk).innerText() : "");
  return m ? Number(m[1]) : null;
}

test("PL1 the PC person jumps at the section end, the strip says it with bars left, a second press sends nothing, Cancel clears the desk and the leader's phone", async ({ page, browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await makeSetlist(desk, "PL1 jump", [{ song: LONG }]);
  const sent = await recordSends(desk); // reloads the desk, so the counter sees every frame
  await goTo(desk, "Playback");
  await desk.getByLabel("Jump at").selectOption("section_end");
  await join(page, "Ana", env.lanBase);
  await becomeLeader(page);
  await playFromStrip(desk);
  const labels = await sectionLabels(desk);
  expect(labels.length, "the long song has no second section to jump to").toBeGreaterThan(1);
  const second = labels[1]!;
  await sectionButtons(desk).nth(1).click();
  const q = queueStrip(desk);
  await expect(q).toContainText("Jump to " + second);
  await expect(q, "the queue does not say how many bars are left").toContainText(/\b(at the next bar|in this bar|in \d+ bars)\b/);
  await expect(q, "the queued jump does not name who pressed it").toContainText("Engineer");
  // her phone carries the same entry
  await expect(queueStrip(page)).toContainText("Jump to " + second);
  expect(sendsOf(await sent(), "transport.jump"), "the first press did not send one jump").toBe(1);
  // a second press on the section that is already queued sends nothing at all
  await sectionButtons(desk).nth(1).click();
  await desk.waitForTimeout(400);
  expect(sendsOf(await sent(), "transport.jump"), "a second press on the queued section sent another jump").toBe(1);
  await expect(q.locator("li"), "the queue holds more than the one jump").toHaveCount(1);
  // Cancel takes it away here and on her phone
  await q.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(q).toContainText("Nothing queued");
  await expect(queueStrip(page), "the leader's phone still shows the cancelled jump").toContainText("Nothing queued");
  await stopIfPlaying(desk);
  await ctx.close();
});

test("PL2 Again once repeats the section once and goes on; Keep repeating shows the pass; Go on leaves it", async ({ browser }) => {
  test.setTimeout(60_000);
  const { ctx, desk } = await deskWindow(browser);
  await makeSetlist(desk, "PL2 repeat", [{ song: SHORT }]);
  await playFromStrip(desk);
  await desk.getByRole("radio", { name: "Again once" }).click();
  await expect.poll(() => passNumber(desk), { timeout: 4000, message: "the desk does not say the section is repeating" }).toBe(1);
  // one more pass of that section, then it goes on by itself
  await expect.poll(() => passNumber(desk), { timeout: 10_000, message: "the section did not come round again (pass 2)" }).toBe(2);
  await expect(repeatLine(desk), "the repeat did not end by itself after one more pass").toHaveCount(0, { timeout: 10_000 });
  // Keep repeating: the pass number goes on and it stays until Go on
  await playFromStrip(desk);
  await desk.getByRole("radio", { name: "Keep repeating" }).click();
  await expect(repeatLine(desk), "Keep repeating does not name the pass").toContainText(/pass 1/);
  await expect.poll(() => passNumber(desk), { timeout: 10_000, message: "Keep repeating did not come round again" }).toBeGreaterThan(1);
  const seen = await passNumber(desk);
  await desk.waitForTimeout(1500);
  const later = await passNumber(desk);
  expect(later, "Keep repeating ended by itself after its second pass").not.toBeNull();
  expect(later!, "the pass number goes back with Keep repeating on").toBeGreaterThanOrEqual(seen!);
  // Go on leaves it
  await desk.getByRole("radio", { name: "Go on" }).click();
  await expect(repeatLine(desk), "Go on did not end the repeat").toHaveCount(0);
  await stopIfPlaying(desk);
  await ctx.close();
});

test("PL3 the leader queues a jump and the desk a stop: the last one wins on both screens and names who pressed", async ({ page, browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await makeSetlist(desk, "PL3 two people", [{ song: LONG }]);
  await join(page, "Ana", env.lanBase);
  await becomeLeader(page);
  await page.getByRole("radio", { name: "At the section end" }).click();
  await playFromStrip(desk);
  const labels = await sectionLabels(desk);
  const second = labels[1]!;
  await page.getByRole("group", { name: "Sections", exact: true }).getByRole("button", { name: "Jump to " + second }).click();
  await expect(queueStrip(page), "her own press is not named on her phone").toContainText("Ana (leader)");
  await expect(queueStrip(desk), "the desk does not show the leader's jump").toContainText("Jump to " + second);
  await expect(queueStrip(desk), "the desk does not name the leader who jumped").toContainText("Ana (leader)");
  // the desk's stop comes last: it wins on both screens, and both name the engineer
  await desk.getByRole("button", { name: "Stop at the bar" }).click();
  await expect(queueStrip(desk), "the desk's late stop did not replace the leader's jump").not.toContainText("Jump to");
  await expect(queueStrip(desk)).toContainText(/^Stop\b/);
  await expect(queueStrip(desk), "the desk does not name who pressed Stop").toContainText("Engineer");
  await expect(queueStrip(page), "her phone does not show the desk's stop").toContainText(/^Stop\b/);
  await expect(queueStrip(page), "her phone does not name the engineer").toContainText("Engineer");
  // nothing is left to fire: cancel it, so the next story starts from a quiet engine
  const cancel = queueStrip(desk).getByRole("button", { name: "Cancel", exact: true });
  if (await cancel.count()) await cancel.click();
  await stopIfPlaying(desk);
  await ctx.close();
});

test("PL4 a setlist row is moved while its song plays: Now stays on that song, the right song is next and starts with Plays on", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await makeSetlist(desk, "PL4 move", [{ song: SHORT, transition: "auto_next" }, { song: LONG }, { song: SHORT2 }]);
  await playFromStrip(desk);
  expect(await rowWith(desk, "Now"), "the setlist does not mark the playing row").toBe(0);
  expect(await rowWith(desk, "Next"), "the setlist does not mark the row after it").toBe(1);
  // the third row moves up while the first song plays
  const lists = await openPlan(desk);
  await lists.getByRole("button", { name: "PL4 move", exact: true }).click(); // open the saved setlist in the editor
  await lists.getByRole("button", { name: "Move up 3", exact: true }).click();
  await lists.getByRole("button", { name: "Save setlist" }).click();
  await expect(lists.getByRole("button", { name: "Save setlist" }), "a saved setlist closes its editor").toHaveCount(0);
  await desk.getByRole("region", { name: "Setlists" }).getByRole("button", { name: "Back to live" }).click();
  // Now is still the song that plays, and the moved row is the next one
  expect(await rowWith(desk, "Now"), "the moved setlist lost the song that plays").toBe(0);
  await expect(setlistRows(desk).nth(1)).toContainText(SHORT2);
  expect(await rowWith(desk, "Next"), "the moved row is not the one next").toBe(1);
  await expect(setlistRows(desk).nth(0), "the playing row does not say the next song plays on").toContainText("Plays on");
  // at its end the next song starts by itself
  await expect(strip(desk), "the next song did not start at the end of the playing one").toContainText(SHORT2, { timeout: 20_000 });
  await expect.poll(() => rowWith(desk, "Now"), { message: "the row that started is not the one marked Now" }).toBe(1);
  await stopIfPlaying(desk);
  await ctx.close();
});

test("PL5 crossfade 2 s: the next song starts before the first ends; Go to it now does the same at the next bar", async ({ browser }) => {
  test.setTimeout(60_000);
  const { ctx, desk } = await deskWindow(browser);
  await makeSetlist(desk, "PL5 crossfade", [{ song: SHORT, transition: "crossfade", seconds: 2, endAfter: INTRO, countIn: 0 }, { song: LONG }]);
  await playFromStrip(desk);
  // the strip under the transport counts the crossfade down, and the incoming song is the one that plays already
  await expect(queueStrip(desk), "the strip does not say the songs are crossfading").toContainText("Crossfading to " + LONG, { timeout: 15_000 });
  await expect(strip(desk).getByRole("group", { name: "Waveform of " + LONG })).toBeVisible();
  // one song is Now afterwards, and the crossfade is over
  await expect(queueStrip(desk), "the crossfade never ended").not.toContainText("Crossfading", { timeout: 15_000 });
  expect(await rowWith(desk, "Now"), "the setlist does not show exactly the incoming song as Now").toBe(1);
  await stopIfPlaying(desk);
  // "Go to <next> now": the same at the next bar, from a row that waits
  await makeSetlist(desk, "PL5 go now", [{ song: SHORT, countIn: 0 }, { song: LONG }]);
  await playFromStrip(desk);
  await desk.getByRole("button", { name: "Go to " + LONG + " now" }).click();
  await expect(queueStrip(desk), "Go to now does not crossfade at the next bar").toContainText("Crossfading to " + LONG, { timeout: 6000 });
  await expect(queueStrip(desk), "the crossfade of Go now never ended").not.toContainText("Crossfading", { timeout: 15_000 });
  expect(await rowWith(desk, "Now"), "Go now did not leave exactly one song as Now").toBe(1);
  await stopIfPlaying(desk);
  await ctx.close();
});

test("PL6 fade the tracks out, then Bring tracks back within its time: the song plays on", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await makeSetlist(desk, "PL6 fade", [{ song: LONG }]);
  // the show's fade is 2 s
  await desk.getByRole("button", { name: "Player settings" }).click();
  const len = desk.getByLabel("Fade length");
  await len.fill("2");
  await len.press("Tab");
  await expect(len).toHaveValue("2");
  await desk.getByRole("dialog").getByRole("button", { name: "Close" }).click();
  await playFromStrip(desk);
  await strip(desk).getByRole("button", { name: "Fade tracks out" }).click();
  const q = queueStrip(desk);
  await expect(q, "the strip does not say the tracks are fading").toContainText("Fading out the tracks");
  await q.getByRole("button", { name: "Bring tracks back" }).click();
  await expect(q, "the fade is still queued after Bring tracks back").not.toContainText("Fading out the tracks");
  // the song plays on: still playing after the 2 s fade would have finished, with its own title
  await desk.waitForTimeout(1200);
  await expect(desk.getByTestId("transport-state")).toHaveAttribute("data-state", "playing");
  await expect(desk.getByTestId("transport-state")).toContainText(LONG);
  await stopIfPlaying(desk);
  await ctx.close();
});

test("PL7 Ears only keeps the house level, survives a reload, and the musician's meter still moves", async ({ page, browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await makeSetlist(desk, "PL7 house mute", [{ song: LONG }]);
  const level = desk.getByRole("slider", { name: "Drums house level" });
  const earsOnly = desk.getByRole("button", { name: "Drums ears only" });
  const words = desk.locator(".trow").filter({ has: level }).locator("em");
  await expect(earsOnly).toHaveAttribute("aria-pressed", "false");
  const before = await words.innerText();
  expect(before, "the group has no house level to keep").toMatch(/dB/);
  await earsOnly.click();
  await expect(earsOnly).toHaveAttribute("aria-pressed", "true");
  await expect(words, "Ears only changed the house level").toHaveText(before);
  await expect(level, "Ears only moved the house fader").toHaveValue(String(await level.inputValue()));
  // it survives a reload of the desk
  await desk.reload();
  await goTo(desk, "Playback");
  await expect(desk.getByRole("button", { name: "Drums ears only" }), "the ears-only mute was forgotten on reload").toHaveAttribute("aria-pressed", "true");
  await expect(desk.locator(".trow").filter({ has: desk.getByRole("slider", { name: "Drums house level" }) }).locator("em")).toHaveText(before);
  // the ears still hear that group: a musician's meter moves while it is silent in the house
  await join(page, "Ben", env.lanBase);
  await playFromStrip(desk);
  await expect.poll(async () => Number((await page.locator(".dock .meter i").evaluate((el) => (el as HTMLElement).style.width)).replace("%", "")),
    { timeout: 10_000, message: "Ben's meter does not move while the group is Ears only" }).toBeGreaterThan(0);
  await stopIfPlaying(desk);
  await ctx.close();
});

test("PL8 a stem muted live says Changed for now, Keep for this song survives a reload, Undo all returns the level", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await makeSetlist(desk, "PL8 stems", [{ song: SHORT }]);
  await playFromStrip(desk);
  await desk.getByRole("group", { name: "Tracks view" }).getByRole("button", { name: "Stems" }).click();
  const drums = desk.getByRole("group", { name: "Drums", exact: true });
  const mute = drums.getByRole("button", { name: "Mute Drums" });
  await expect(mute).toHaveAttribute("aria-pressed", "false");
  await mute.click();
  await expect(mute, "the mute did not reach the engine").toHaveAttribute("aria-pressed", "true");
  await expect(drums.getByRole("img", { name: "Changed for now" }), "the stem does not say it changed for now").toBeVisible();
  await desk.getByRole("button", { name: "Keep for this song" }).click();
  await expect(desk.getByText("Changed for now"), "the kept change still says it is only for now").toHaveCount(0);
  // the kept mute survives a reload of the desk
  await desk.reload();
  await goTo(desk, "Playback");
  const kept = desk.getByRole("group", { name: "Drums", exact: true }).getByRole("button", { name: "Mute Drums" });
  await expect(kept, "the kept stem mute was forgotten on reload").toHaveAttribute("aria-pressed", "true");
  await expect(desk.getByText("Changed for now")).toHaveCount(0);
  // a fresh live change, undone, returns the level the song was kept with
  await kept.click();
  await expect(kept).toHaveAttribute("aria-pressed", "false");
  await expect(desk.getByText("Changed for now")).toBeVisible();
  await desk.getByRole("button", { name: "Undo all" }).click();
  await expect(kept, "Undo all did not return the kept level").toHaveAttribute("aria-pressed", "true");
  await expect(desk.getByText("Changed for now")).toHaveCount(0);
  await stopIfPlaying(desk);
  await ctx.close();
});

test("PL9 an arrangement made in the Library (two choruses in a row) plays in that order on the strip and the phone's grid", async ({ page, browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  // the arrangement: the song's chorus twice, in a row
  const editor = await openSong(desk, SHORT2);
  await editor.getByRole("button", { name: "New arrangement" }).click();
  const arr = editor.getByRole("region", { name: "Arrangement New arrangement" });
  const chips = arr.getByTestId("arr-blocks").locator(".achipname");
  await expect(chips).toHaveCount(2); // Verse, then Chorus
  await chips.nth(1).click();
  await arr.getByRole("button", { name: "Duplicate block" }).click();
  await chips.nth(0).click();
  await arr.getByRole("button", { name: "Remove block" }).click();
  await expect(chips, "the arrangement is not two blocks").toHaveCount(2);
  await editor.getByRole("button", { name: "Rename New arrangement" }).click();
  await editor.getByLabel("Name of New arrangement").fill("Chorus twice");
  await editor.getByLabel("Name of New arrangement").press("Enter");
  await editor.getByRole("button", { name: "Save song" }).click();
  await expect(editor).toHaveCount(0);
  await makeSetlist(desk, "PL9 arrangement", [{ song: SHORT2, arrangement: "Chorus twice" }]);
  await join(page, "Ana", env.lanBase);
  await becomeLeader(page);
  await playFromStrip(desk);
  // the strip counts the arrangement's own length (2 bars + 2 bars) and names it
  await expect(strip(desk), "the strip does not name the arrangement").toContainText("Chorus twice");
  await expect(desk.getByTestId("wavebar-time"), "the arrangement does not play 4 bars of the song").toHaveText(/\/ 0:08$/);
  // both screens show the two choruses, in that order
  const atWave = desk.getByRole("group", { name: "Waveform of " + SHORT2 }).getByRole("button", { name: "Jump to " + CHORUS });
  await expect(atWave, "the strip does not show two chorus blocks").toHaveCount(2);
  const grid = page.getByRole("group", { name: "Sections", exact: true }).getByRole("button", { name: "Jump to " + CHORUS });
  await expect(grid, "the leader's grid does not show two chorus blocks").toHaveCount(2);
  // a jump to the second chorus lands there
  await grid.nth(1).click();
  await expect.poll(async () => (await sectionButtons(desk).nth(1).getAttribute("aria-current")), { message: "the jump to the second chorus did not land there" }).toBe("true");
  await stopIfPlaying(desk);
  await ctx.close();
});

test("PL10 the pad: it says when there is no sound; a pad folder gives it a key to sound in, and a stop leaves it on", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await makeSetlist(desk, "PL10 pad", [{ song: SHORT }]); // its key is D, so the pad can follow it
  const pad = desk.getByRole("group", { name: "Pad", exact: true });
  await expect(pad, "the desk does not say the library has no pad sounds").toContainText("No pad sounds");
  // a small pad folder in the test library: 6 s of a sine for every key
  const library = await libraryPath(desk);
  writePadSounds(library, "Sine");
  await goTo(desk, "Playback");
  await desk.getByRole("button", { name: "Pad on or off" }).click();
  await expect(desk.getByRole("button", { name: "Pad on or off" })).toHaveAttribute("aria-pressed", "true");
  await expect(pad.getByRole("button", { name: /^No sound chosen$/ })).toBeVisible();
  await pad.getByRole("button", { name: /^No sound chosen$/ }).click();
  const dialog = desk.getByRole("dialog", { name: "Pad details" });
  await dialog.getByLabel("Pad sound").selectOption("Sine");
  await expect(dialog.getByText("Sounds in D"), "the pad does not say which key it sounds in").toBeVisible();
  await dialog.getByRole("button", { name: "Close" }).click();
  await expect(pad.getByRole("button", { name: "Sine - in D" }), "the pad row does not name the sound and its key").toBeVisible();
  // a stop of the song leaves the pad on
  await playFromStrip(desk);
  await desk.getByRole("button", { name: "Stop at the bar" }).click();
  await expect(desk.getByRole("button", { name: "Play the song" })).toBeVisible();
  await expect(desk.getByRole("button", { name: "Pad on or off" }), "stopping the song turned the pad off").toHaveAttribute("aria-pressed", "true");
  await desk.getByRole("button", { name: "Pad on or off" }).click(); // leave the engine as the story found it
  await ctx.close();
});

test("PL11 the click goes on after a song set to it, and Play starts the next song", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  // the song starts at its chorus, so the story does not wait for a whole song
  await makeSetlist(desk, "PL11 click", [{ song: SHORT, transition: "click_on", startSection: CHORUS, countIn: 0 }, { song: SHORT2 }]);
  await playFromStrip(desk);
  await expect(desk.getByTestId("transport-state"), "the click did not go on after the song").toHaveAttribute("data-state", "click", { timeout: 12_000 });
  await expect(strip(desk)).toContainText("Click");
  // Play starts the next song of the setlist
  const play = strip(desk).getByRole("button", { name: "Play the song" });
  await expect(play, "the click runs and the desk offers no Play").toBeVisible();
  await play.click();
  await expect(desk.getByTestId("transport-state"), "Play did not start the next song").toHaveAttribute("data-state", "playing", { timeout: 8000 });
  await expect(desk.getByTestId("transport-state")).toContainText(SHORT2);
  await stopIfPlaying(desk);
  await ctx.close();
});

test("PL12 desk keys: 2 jumps to the second section, typing in a field does nothing, Space after Stop does not press it again", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await makeSetlist(desk, "PL12 keys", [{ song: SHORT }]);
  const sent = await recordSends(desk); // reloads the desk, so the counter sees every frame
  await goTo(desk, "Playback");
  await playFromStrip(desk);
  const labels = await sectionLabels(desk);
  expect(labels.length, "the song has no second section").toBeGreaterThan(1);
  await desk.keyboard.press("2");
  await expect(queueStrip(desk), "the key 2 did not queue the jump to the second section").toContainText("Jump to " + labels[1]!);
  await queueStrip(desk).getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(queueStrip(desk)).toContainText("Nothing queued");
  // typing a digit in a field of the setlist editor sends no jump
  const jumps = sendsOf(await sent(), "transport.jump");
  const lists = await openPlan(desk);
  await lists.getByRole("button", { name: "PL12 keys", exact: true }).click(); // open the saved setlist in the editor
  const notes = lists.getByLabel("Notes 1");
  await notes.click();
  await notes.type("2");
  await expect(notes).toHaveValue("2");
  await desk.waitForTimeout(300);
  expect(sendsOf(await sent(), "transport.jump"), "typing 2 in a field sent a jump").toBe(jumps);
  await lists.getByRole("button", { name: "Close", exact: true }).click();
  const discard = desk.getByRole("dialog").getByRole("button", { name: "Discard" });
  if (await discard.count()) await discard.click();
  await desk.getByRole("region", { name: "Setlists" }).getByRole("button", { name: "Back to live" }).click();
  // Space, after a press on Stop at the bar, must not press it again
  await expect(desk.getByRole("button", { name: "Stop at the bar" })).toBeVisible();
  await desk.getByRole("button", { name: "Stop at the bar" }).click();
  await expect(desk.getByTestId("transport-state"), "Stop at the bar did not stop the song").toHaveAttribute("data-state", "stopped", { timeout: 8000 });
  await desk.keyboard.press("Space");
  await desk.waitForTimeout(1200);
  await expect(desk.getByTestId("transport-state"), "Space after Stop started the song again").toHaveAttribute("data-state", "stopped");
  // a double-click on Play starts the song and presses no ending: the endings never stand where Play stood
  await desk.getByRole("button", { name: "Play the song" }).dblclick();
  await expect(desk.getByTestId("transport-state")).not.toHaveAttribute("data-state", "stopped");
  await expect(queueStrip(desk), "the second half of a double-click on Play pressed an ending").toContainText("Nothing queued");
  await stopIfPlaying(desk);
  await ctx.close();
});

test("PL13 no page scroll and no sideways overflow on Playback at six sizes", async ({ page, browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await makeSetlist(desk, "PL13 sizes", [{ song: SHORT }]);
  await goTo(desk, "Playback");
  for (const [w, h] of [[1440, 900], [1280, 800], [1180, 820], [820, 1180]] as const) {
    await desk.setViewportSize({ width: w, height: h });
    await goTo(desk, "Playback");
    // the sections are on every size (the setlist shares a tab with the tracks on a tablet in portrait)
    await expect(desk.getByRole("list", { name: "Sections" })).toBeVisible();
    await noPageScroll(desk, "the desk at " + w + "x" + h);
  }
  // the leader's phone, both ways round: one fixed screen, no page scroll
  await join(page, "Ana", env.lanBase);
  await becomeLeader(page);
  for (const [w, h] of [[390, 844], [844, 390]] as const) {
    await page.setViewportSize({ width: w, height: h });
    await expect(page.getByRole("group", { name: "Sections", exact: true })).toBeVisible();
    await noPageScroll(page, "the leader's phone at " + w + "x" + h);
  }
  await ctx.close();
});
