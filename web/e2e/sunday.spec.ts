// The Sunday stories of docs/research/17-sunday-stories.md, wave 1 (section F items 1-5).
// Each test is one person in a real moment: the desk at 1440x900, a musician's phone that always opens on the LAN
// address (a phone on localhost is the engineer and carries powers a real phone has not). The behaviour these tests
// describe is not built yet, so every test fails at its own line, not in the band made by prepareBand.

import { env, expect, test } from "./support/fixtures";
import { ensureMusician, goTo, openPlan } from "./support/desk";
import { becomeLeader, deskWindow, healthChip, join, prepareBand, SETLIST } from "./support/phone";
import {
  barFields, freeNeighbourOutput, insideWindow, liesInside, listeningCount, loadSetlist, messageButton, messageDialog,
  overScreen, playFromStrip, playheadBar, saveTwoSongSetlist, scrollBox, scrollStripsToEnd, seconds, sendMessage, songBars,
  strip, stripTitle, topBar, visiblePart,
} from "./support/sunday";

const escapeRe = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

test.beforeAll(async ({ browser }) => {
  await prepareBand(browser);
});

test("T1 a phone on the WebRTC path hears its mix", async ({ page }) => {
  await join(page, "Ben", env.lanBase, "/?audio=webrtc");
  // the mix arrives on the data channel: the health chip names a delay (no figure while no packet is played)
  await expect.poll(async () => (await healthChip(page).textContent()) ?? "", { timeout: 10_000 }).toMatch(/\d+ ms/);
  await healthChip(page).click();
  const sheet = page.getByRole("dialog", { name: "Connection" });
  // the Path row says WebRTC, not the fallback (the phone used /audio instead)
  await expect(sheet.locator(".srow", { hasText: "Path" }).locator(".val")).toHaveText(/^WebRTC$/);
});

test("P6 bug: a musician's phone names the song that is playing", async ({ page, browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await join(page, "Ben", env.lanBase);
  await loadSetlist(desk, SETLIST);
  const title = await stripTitle(desk);
  await playFromStrip(desk); // the setlist's first song, from the strip under the top bar
  const card = page.getByTestId("mix-wave");
  await expect(card).toBeVisible();
  await expect(card).toContainText(title); // today the phone says "No song loaded" while the desk plays
  await expect(card).not.toContainText("No song loaded");
  await ctx.close();
});

test("U1 bug: Stop listening frees the seat at once", async ({ page, browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await join(page, "Ben", env.lanBase);
  await expect.poll(() => listeningCount(desk), { timeout: 15_000 }).toBeGreaterThanOrEqual(1);
  const before = await listeningCount(desk);
  await page.getByRole("button", { name: "Settings" }).click();
  await page.getByRole("button", { name: "Stop listening" }).click();
  // today the desk keeps counting Ben as listening, 30 s later and after a reload too
  await expect.poll(() => listeningCount(desk), { timeout: 3000, message: "the desk still counts the seat that left" }).toBe(before - 1);
  await goTo(desk, "Musicians");
  await expect(desk.getByRole("article", { name: "Ben" })).toContainText("Not joined yet");
  await ctx.close();
});

test("P1 one click jumps to a section from any page", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await loadSetlist(desk, SETLIST);
  await goTo(desk, "Mix");
  await playFromStrip(desk);
  const bar = strip(desk);
  const jumps = bar.getByRole("button", { name: /^Jump to / });
  await expect(jumps.nth(1)).toBeVisible(); // today the strip's sections are not buttons that jump
  const label = (((await jumps.nth(1).getAttribute("aria-label")) ?? (await jumps.nth(1).innerText()))).replace(/^Jump to /, "").trim();
  await jumps.nth(1).click();
  await expect(desk.getByText("Jump to " + label + " at the next bar")).toBeVisible({ timeout: 1000 });
  // the jump lands: the strip marks the section as current, or the transport text names it
  const current = async (): Promise<boolean> => {
    const marked = bar.locator('[aria-current="true"], [data-current="true"]').filter({ hasText: label });
    if ((await marked.count()) > 0) return true;
    return (await desk.getByText(new RegExp("(Now: |Playing - )" + escapeRe(label))).count()) > 0;
  };
  await expect.poll(current, { timeout: 5000, message: "the strip does not show " + label + " as the current section" }).toBe(true);
  await ctx.close();
});

test("P5 the next song starts in one press from the top strip", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await loadSetlist(desk, SETLIST);
  const title = await stripTitle(desk);
  await saveTwoSongSetlist(desk, "Two songs", title); // stopped on song 1: only a stopped setlist can be loaded
  await goTo(desk, "Mix");
  await desk.getByRole("button", { name: "Play next song" }).click(); // today there is no such button on any page
  await expect(strip(desk).getByText("Counting in")).toBeVisible({ timeout: 2000 });
  await goTo(desk, "Playback");
  await expect(desk.getByRole("region", { name: "Setlist now" }).locator("li").nth(1)).toContainText("Now");
  await ctx.close();
});

test("P8 desk notices never move the page", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await goTo(desk, "Mix");
  const fader = desk.getByRole("slider", { name: "Kick", exact: true });
  await expect(fader).toBeVisible();
  const top = (await fader.boundingBox())!.y;
  await desk.getByRole("button", { name: "Fade all ears" }).click();
  await expect(desk.getByText("Ears are faded")).toBeVisible();
  const fadedTop = (await fader.boundingBox())!.y;
  expect(Math.abs(fadedTop - top), "the notice pushed the mix page down").toBeLessThanOrEqual(1);
  await desk.getByRole("button", { name: /Bring (ears back|them back)/ }).first().click();
  await expect(desk.getByText("Ears are faded")).toHaveCount(0);
  const backTop = (await fader.boundingBox())!.y;
  expect(Math.abs(backTop - top), "bringing the ears back moved the mix page").toBeLessThanOrEqual(1);
  await ctx.close();
});

test("W1 setlists: duplicate, search, delete asks first", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await loadSetlist(desk, SETLIST);
  const title = await stripTitle(desk);
  await saveTwoSongSetlist(desk, "Week set one", title); // its own setlist, so the story does not depend on another test
  const lists = await openPlan(desk); // the setlists and their editor live behind Plan
  const copy = "Week set one copy";
  await lists.getByRole("button", { name: "Duplicate Week set one", exact: true }).click(); // today a setlist cannot be copied
  await expect(lists.getByRole("button", { name: copy, exact: true })).toBeVisible();
  // the copy holds the same songs
  await lists.getByRole("button", { name: copy, exact: true }).click();
  await expect(lists.getByLabel("Song 1").locator("option:checked")).toHaveText(title);
  // the song picker searches as you type (one part of the title keeps the song, "zzzz" leaves nothing)
  await lists.getByRole("button", { name: "Add song", exact: true }).click();
  const picker = lists.getByRole("region", { name: "Add a song" });
  const search = picker.getByLabel("Search songs");
  await expect(search).toBeVisible();
  await search.fill(title.split(" ")[0]!);
  await expect(picker.getByText(title).first()).toBeVisible();
  await search.fill("zzzz");
  await expect(picker.getByText(title)).toHaveCount(0);
  await picker.getByRole("button", { name: "Close" }).click();
  // deleting asks first; Cancel leaves the setlist where it was
  await lists.getByRole("button", { name: "Delete setlist", exact: true }).click();
  const confirm = desk.getByRole("dialog");
  await expect(confirm.getByRole("button", { name: "Cancel" })).toBeVisible();
  await confirm.getByRole("button", { name: "Cancel" }).click();
  await expect(lists.getByRole("button", { name: copy, exact: true })).toBeVisible();
  await ctx.close();
});

test("U4 listen at the PC: picking Listen on a free output makes a stereo pair, and Solo has somewhere to play", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await goTo(desk, "Routing");
  const out = await freeNeighbourOutput(desk); // a row whose next output carries nothing
  await desk.getByRole("combobox", { name: "Kind of output " + out, exact: true }).selectOption("listen");
  const row = desk.locator("tr").filter({ has: desk.getByRole("combobox", { name: "Kind of output " + out, exact: true }) });
  // the headphones sit on the pair, as ONE stereo listen output carrying solo
  await expect(row.getByRole("checkbox", { name: "Stereo output " + out, exact: true })).toBeChecked();
  await expect(row).toContainText("with " + (out + 1));
  await expect(row.getByRole("combobox", { name: "Source of output " + out, exact: true })).toHaveValue("solo");
  const kinds = desk.getByRole("combobox", { name: /^Kind of output/ });
  let listens = 0;
  for (let i = 0; i < (await kinds.count()); i++) if ((await kinds.nth(i).inputValue()) === "listen") listens++;
  expect(listens, "an older listen row was left behind").toBe(1);
  // nothing was refused, and Solo now has somewhere to play
  await expect(desk.getByText(/need two outputs side by side|is the last one/)).toHaveCount(0);
  await goTo(desk, "Mix");
  await expect(desk.getByText(/Solo has nowhere to play/)).toHaveCount(0);
  await ctx.close();
});

test("U5 the house mix can be heard at the PC", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await goTo(desk, "Playback");
  const card = desk.getByRole("region", { name: "Ears and house" });
  const listen = card.getByRole("button", { name: "Listen to the house" });
  await expect(listen).toHaveAttribute("aria-pressed", "false");
  await listen.click();
  await expect(listen).toHaveAttribute("aria-pressed", "true");
  const banner = desk.getByTestId("listening");
  await expect(banner).toContainText("Listening: the house mix");
  await desk.getByRole("button", { name: "Clear solo" }).click();
  await expect(banner).toHaveCount(0);
  await expect(listen).toHaveAttribute("aria-pressed", "false");
  await ctx.close();
});

// The Sunday stories of docs/research/17-sunday-stories.md, wave 2 (U3, P4, P7, W2, W3). Same rules as wave 1: the desk
// at 1280x720, every phone on env.lanBase, and each test fails at the line that states the behaviour not built yet.

test("U3 the Mix page keeps Me, Click and Guide in view", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await goTo(desk, "Mix");
  await desk.getByRole("group", { name: "Musician" }).getByRole("button", { name: /Ben/ }).click(); // a musician is picked
  const click = desk.getByRole("slider", { name: "Click", exact: true });
  const guide = desk.getByRole("slider", { name: "Guide", exact: true });
  await expect(click).toBeAttached();
  await expect(guide).toBeAttached();
  // nothing is scrolled: both faders lie inside the window as the page opens (today they sit off to the right)
  expect(await insideWindow(desk, click), "the Click fader sits off to the right of the window").toBe(true);
  expect(await insideWindow(desk, guide), "the Guide fader sits off to the right of the window").toBe(true);
  // the ones that stay put live in the pinned group at the left of the console (measured while nothing is scrolled)
  const pinned = desk.getByRole("group", { name: "Pinned strips" });
  await expect(pinned.getByRole("slider", { name: "Click", exact: true })).toBeVisible();
  await expect(pinned.getByRole("slider", { name: "Guide", exact: true })).toBeVisible();
  const left = (await pinned.boundingBox())!.x;
  const first = (await desk.getByRole("region", { name: "Desk channels", exact: true }).boundingBox())!.x;
  expect(left, "the pinned strips are not at the left of the console").toBeLessThan(first);
  // and the far end of the strip row does not carry them out of the window either
  await scrollStripsToEnd(desk);
  expect(await insideWindow(desk, click), "scrolling the strips moved the Click fader out of the window").toBe(true);
  expect(await insideWindow(desk, guide), "scrolling the strips moved the Guide fader out of the window").toBe(true);
  await ctx.close();
});

test("P4 the leader fades the tracks out and the band carries on", async ({ page, browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await loadSetlist(desk, SETLIST); // the setlist's first song, stopped
  // the song must still be playing when she taps, and for the 3 s fade after it: check its length first
  const [at, len] = (await desk.getByTestId("wavebar-time").innerText()).split("/").map((x) => seconds(x.trim()));
  expect(len, "the test song is too short to still play through a 3 s fade").toBeGreaterThanOrEqual(8);
  expect(at, "the song is not at its start").toBeLessThanOrEqual(1);
  await join(page, "Ana", env.lanBase);
  await becomeLeader(page);
  await page.getByRole("button", { name: "Play", exact: true }).click(); // the leader's phone starts the setlist
  await expect(page.getByText(/^Playing/)).toBeVisible({ timeout: 10_000 }); // after its 2 bar count-in
  const fade = page.getByRole("button", { name: "Fade tracks out" });
  await expect(fade, "the leader has no Fade tracks out button").toBeVisible();
  await fade.click();
  await expect(page.getByText("Fading out the tracks"), "her phone does not say the tracks are fading").toBeVisible({ timeout: 1000 });
  // the desk says it in both places (the strip's pending line and the queue of the Playback page): the strip is the one
  // every page carries, and it names who pressed it
  await expect(desk.getByTestId("wavebar-pending"), "the desk's strip does not say the tracks are fading").toContainText("Fading out the tracks", { timeout: 2000 });
  await expect(desk.getByTestId("wavebar-pending"), "the desk's strip does not name who pressed it").toContainText("Ana", { timeout: 2000 });
  await expect(page.getByText(/^Stopped/), "her phone does not say the song stopped after the fade").toBeVisible({ timeout: 6000 });
  await ctx.close();
});

test("P7 Ben jumps to a group in one tap", async ({ page }) => {
  await join(page, "Ben", env.lanBase); // his mix, on a phone (390x844, the LAN door)
  const jump = page.getByRole("group", { name: "Jump to a group" });
  const tracks = jump.getByRole("button", { name: "Tracks", exact: true });
  await expect(tracks, "no Jump to a group control holds a Tracks button").toBeVisible();
  await tracks.click(); // one tap: its own moment, before anything else moves the list
  const list = page.getByRole("region", { name: "Tracks", exact: true });
  const area = visiblePart(page, await scrollBox(list)); // the visible part of the container the mix list scrolls in
  const head = list.getByRole("button", { name: /^Tracks/ }).first(); // the region's heading
  await expect.poll(async () => liesInside(await head.boundingBox(), area), { timeout: 1000, message: "the Tracks region did not come into view" }).toBe(true);
});

test("W2 sections from text", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await loadSetlist(desk, SETLIST);
  const title = await stripTitle(desk);
  await goTo(desk, "Library");
  await desk.getByRole("button", { name: "Edit " + title }).click();
  const editor = desk.getByRole("region", { name: "Song editor" });
  await expect(editor).toBeVisible();
  // "Intro 1, Verse 2, Chorus 2" needs 5 bars of song, ending on bar 6
  const bars = Number(/\((\d+) bars at/.exec(await editor.innerText())?.[1] ?? 0);
  expect(bars, "the test song has fewer bars than the sections schema").toBeGreaterThanOrEqual(6);
  const text = editor.getByLabel("Sections as text");
  await expect(text, "the editor has no Sections as text box").toBeVisible();
  await text.fill("Intro 1, Verse 2, Chorus 2");
  const rows = editor.getByRole("table", { name: "Sections" }).locator("tbody tr");
  const before = await rows.count();
  const wasStart = await barFields(editor, "Start");
  const use = editor.getByRole("button", { name: "Use these sections" });
  await expect(use).toBeVisible();
  await use.click();
  if (before > 0) {
    // the song already has sections: it asks before it throws them away, and Cancel changes nothing
    const dialog = desk.getByRole("dialog");
    await expect(dialog.getByRole("heading", { name: "Replace the " + before + " sections?" })).toBeVisible();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toHaveCount(0);
    await expect(rows).toHaveCount(before);
    expect(await barFields(editor, "Start"), "Cancel changed the section rows").toEqual(wasStart);
    await use.click();
    await desk.getByRole("dialog").getByRole("button", { name: "Replace" }).click();
  }
  await expect(rows).toHaveCount(3);
  // each section starts on the bar the one before it ends
  expect(await barFields(editor, "Start"), "the sections do not start on bars 1, 2 and 4").toEqual([1, 2, 4]);
  expect(await barFields(editor, "End"), "the sections do not end on bars 2, 4 and 6").toEqual([2, 4, 6]);
  expect([await editor.getByLabel("Label 1").inputValue(), await editor.getByLabel("Label 2").inputValue(), await editor.getByLabel("Label 3").inputValue()]).toEqual(["Intro", "Verse", "Chorus"]);
  await ctx.close();
});

test("W3 tap a section start while the song plays", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await loadSetlist(desk, SETLIST);
  const title = await stripTitle(desk);
  await playFromStrip(desk); // the song runs from the strip under the top bar
  await goTo(desk, "Library");
  await desk.getByRole("button", { name: "Edit " + title }).click();
  const editor = desk.getByRole("region", { name: "Song editor" });
  await expect(editor).toBeVisible();
  const rows = editor.getByRole("table", { name: "Sections" }).locator("tbody tr");
  const before = await rows.count();
  const wasStart = await barFields(editor, "Start");
  const mark = editor.getByRole("button", { name: "Mark a section here" });
  await expect(mark, "the editor has no Mark a section here button").toBeVisible();
  // a tap is often a little late: press only once the nearest bar is one that does not already start a section
  let at: number | null = null;
  await expect.poll(async () => {
    const bar = await playheadBar(desk); // the bar the strip names as she presses
    if (bar === null || bar < 2 || wasStart.includes(bar)) return false;
    at = bar;
    return true;
  }, { timeout: 20_000, message: "the strip never named a bar at least 2 that is not already a section start" }).toBe(true);
  await mark.click();
  await expect(rows, "the press did not add one section start").toHaveCount(before + 1);
  const fresh = (await barFields(editor, "Start")).filter((b) => !wasStart.includes(b));
  expect(fresh.length, "no section row starts on a bar the rows did not have").toBe(1);
  const start = fresh[0]!;
  expect(Number.isInteger(start), "the new section does not start on a bar line").toBe(true);
  expect(Math.abs(start - at!), "the new section is not on the bar nearest the playhead").toBeLessThanOrEqual(1);
  await ctx.close();
});

// The Sunday stories of docs/research/17-sunday-stories.md, wave 3 (P6, F2, W4; CORE-API section 11, the entry
// "2026-11-27 Sunday wave 3"). Same rules as waves 1 and 2: every phone on env.lanBase, and each test fails at the line
// that states the behaviour not built yet.

test("P6 a message reaches the band, and the sender sees it was seen", async ({ page, browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await ensureMusician(desk, "Caro"); // a third musician, so a message can go to one phone and not another
  const caroCtx = await browser.newContext({ viewport: { width: 390, height: 844 }, baseURL: env.lanBase });
  const caro = await caroCtx.newPage();
  await join(caro, "Caro", env.lanBase); // her own phone, on the LAN door
  await join(page, "Ana", env.lanBase); // the leader's phone
  await becomeLeader(page);
  // the desk's top bar opens the dialog: "To", the ready-made texts, "Your message", "Send"
  await expect(messageButton(topBar(desk)), "the desk's top bar has no Message the band button").toBeVisible();
  await messageButton(topBar(desk)).click();
  const dialog = messageDialog(desk);
  await expect(dialog).toBeVisible();
  const options = await dialog.getByLabel("To").locator("option").evaluateAll((els) => els.map((e) => (e.textContent ?? "").trim()));
  expect(options, "the To list does not offer Everyone and each musician").toEqual(expect.arrayContaining(["Everyone", "Caro"]));
  await expect(dialog.getByRole("button", { name: "Check your earbuds", exact: true }), "the dialog offers no ready-made text").toBeVisible();
  await expect(dialog.getByLabel("Your message")).toBeVisible();
  await sendMessage(desk, "Caro", "Check your earbuds");
  // her phone shows it over the top of the screen, and names the sender
  await expect(overScreen(caro, "Check your earbuds"), "Caro's phone did not show the message within 2 s").toBeVisible({ timeout: 2000 });
  await expect(overScreen(caro, "Engineer"), "the message on Caro's phone does not say who sent it").toBeVisible();
  await expect(dialog.getByText("Seen by Caro"), "the desk does not show that Caro saw it").toBeVisible({ timeout: 3000 });
  // it goes away by itself: nothing is typed, nothing is tapped
  await expect(overScreen(caro, "Check your earbuds"), "the message is still on Caro's phone after 8 s").toHaveCount(0, { timeout: 8000 });
  // the leader sends from her own phone to everyone: the message button lives in the Leader tab's More sheet
  await page.getByRole("button", { name: "More" }).click();
  // each setlist row says what waits after it, in one chip, beside the buttons the sheet already had
  await expect(page.getByRole("dialog", { name: "More" }).getByText(/^(Waits|Plays on|Crossfades \d+ s|Overlaps \d+ s|Click goes on)$/).first(),
    "the leader's setlist rows say nothing about the transition").toBeVisible();
  await expect(messageButton(page), "the leader's More sheet has no Message the band button").toBeVisible();
  await messageButton(page).click();
  await expect(messageDialog(page)).toBeVisible();
  await sendMessage(page, "Everyone", "Last time");
  await expect(overScreen(caro, "Last time"), "Caro's phone did not show the leader's message within 2 s").toBeVisible({ timeout: 2000 });
  await expect(overScreen(caro, "Ana (leader)"), "the message does not say it came from the leader").toBeVisible();
  await caroCtx.close();
  await ctx.close();
});

test("F2 the WiFi drops for 3 seconds and the sound comes back from quiet", async ({ browser }) => {
  const ctx = await browser.newContext({ viewport: { width: 390, height: 844 }, baseURL: env.lanBase });
  const phone = await ctx.newPage();
  await join(phone, "Ben", env.lanBase); // his own phone, on the LAN door, listening
  const off = Date.now();
  await ctx.setOffline(true); // the phone's audio packets stop; its socket stays open
  const gap = overScreen(phone, "Reconnecting: no sound from the server");
  // today the phone says nothing while the network is gone: only its delay number climbs
  await expect(gap, "Ben's phone does not say the sound stopped within 2.5 s").toBeVisible({ timeout: 2500 });
  const left = 3000 - (Date.now() - off);
  if (left > 0) await phone.waitForTimeout(left);
  await ctx.setOffline(false);
  await expect(overScreen(phone, "Sound is fading in"), "the sound does not come back from quiet within 4 s").toBeVisible({ timeout: 4000 });
  await expect(phone.getByText("Reconnecting"), "the phone still says Reconnecting after the sound is back").toHaveCount(0);
  await expect(gap, "the phone still says there is no sound from the server").toHaveCount(0);
  await ctx.close();
});

test("W4 a rubato song gets a tap tempo and a tempo per section", async ({ browser }) => {
  const { ctx, desk } = await deskWindow(browser);
  await loadSetlist(desk, SETLIST);
  const title = await stripTitle(desk);
  await goTo(desk, "Library");
  await desk.getByRole("button", { name: "Edit " + title }).click();
  const editor = desk.getByRole("region", { name: "Song editor" });
  await expect(editor).toBeVisible();
  const rows = editor.getByRole("table", { name: "Sections" }).locator("tbody tr");
  if ((await rows.count()) < 2) {
    // the story needs two sections: give it three from the box, save, and open the saved song again
    await editor.getByLabel("Sections as text").fill("Intro 2, Verse 4, Chorus 4");
    await editor.getByRole("button", { name: "Use these sections" }).click();
    const replace = desk.getByRole("dialog").getByRole("button", { name: "Replace" });
    if ((await replace.count()) > 0) await replace.click();
    await editor.getByRole("button", { name: "Save song" }).click();
    await expect(editor).toHaveCount(0);
    await desk.getByRole("button", { name: "Edit " + title }).click();
    await expect(editor).toBeVisible();
  }
  const taps = editor.getByRole("button", { name: "Tap tempo" });
  await expect(taps, "the song editor has no Tap tempo button").toBeVisible();
  const bpm = editor.getByLabel("Tempo", { exact: true });
  // five presses on the page's own timer, exactly half a second apart (Playwright's own clicks cost ~525 ms each)
  await taps.evaluate(async (button) => {
    for (let i = 0; i < 5; i++) {
      if (i > 0) await new Promise((done) => setTimeout(done, 500));
      (button as HTMLElement).click();
    }
  });
  await expect.poll(async () => Math.abs(Number(await bpm.inputValue()) - 120), { timeout: 3000, message: "the five taps did not set the song's tempo near 120" }).toBeLessThanOrEqual(4);
  // row 2's own tempo slows the bars after it, so the song is fewer bars long
  const before = await songBars(editor);
  const slower = editor.getByLabel("Tempo 2", { exact: true });
  await expect(slower, "section row 2 has no Tempo field").toBeVisible();
  await slower.fill("60");
  await slower.press("Tab");
  await expect.poll(() => songBars(editor), { timeout: 3000, message: "the song still counts " + before + " bars with a slower tempo after row 2" }).toBeLessThan(before);
  await editor.getByRole("button", { name: "Save song" }).click();
  await expect(editor).toHaveCount(0);
  await desk.getByRole("button", { name: "Edit " + title }).click();
  await expect(editor.getByLabel("Tempo 2", { exact: true }), "row 2's tempo was not saved with the song").toHaveValue("60");
  await ctx.close();
});
