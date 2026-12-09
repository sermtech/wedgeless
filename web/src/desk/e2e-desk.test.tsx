// @vitest-environment jsdom
// The E2E desk failures (docs/research/14-e2e-desk.md), each as the behaviour the engineer sees.
import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(cleanup);
/** the setlists and their editor live in the Playback page's third pane, behind Plan */
const openPlan = async (user: ReturnType<typeof userEvent.setup>) => {
  await user.click(await screen.findByRole("button", { name: "Plan" }));
  return screen.findByRole("region", { name: "Setlists" });
};
const open = (page: string, opts: Parameters<typeof createFakeDesk>[0] = {}) => {
  const fake = createFakeDesk(opts);
  render(<App backend={fake.backend} initialPage={page} />);
  return fake;
};

describe("Setlists", () => {
  it("Load selects a setlist the engine has not loaded, and Playback then shows it and its songs", async () => {
    const fake = open("playback", { setlistLoaded: false });
    const user = userEvent.setup();
    expect(screen.getByText("No setlist loaded.")).toBeTruthy();
    const lists = await openPlan(user);
    await user.click(within(lists).getByRole("button", { name: "Load Sunday Set A" }));
    await waitFor(() => expect(fake.callsOf("selectSetlistItem")[0]!.args).toEqual(["sunday", 0]));
    await user.click(within(lists).getByRole("button", { name: "Back to live" }));
    expect((await screen.findByLabelText("Setlist now")).textContent).toContain("Sunday Set A");
    expect(within(screen.getByLabelText("Setlist now")).getByRole("button", { name: "Gentle Hill" })).toBeTruthy();
  });

  it("Play with nothing loaded says what to do, not the bare error code", async () => {
    open("playback", { setlistLoaded: false });
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Play the song" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).not.toBe("not_found");
    expect(alert.textContent).toMatch(/setlist/i);
  });

  it("a refusal banner goes away when you open another page", async () => {
    open("playback", { setlistLoaded: false });
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Play the song" }));
    await screen.findByRole("alert");
    await user.click(screen.getByRole("button", { name: "Mix" }));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("the queued action and the section line use section names, not ids", async () => {
    const fake = open("playback");
    fake.setTransport({ state: "playing", section_id: "verse-1", queue: [{ id: 1, type: "jump", by: "Ana", bars_left: 1, section_id: "chorus-1", at_sample: 1 }] });
    expect((await screen.findByText("Jump to Chorus 1 at the next bar - Ana")).textContent).toBe("Jump to Chorus 1 at the next bar - Ana");
    expect(screen.getByText(/^Now: /).textContent).toContain("Now: Verse 1");
  });

  it("the Add a song picker closes with the setlist: saving and opening it again does not show it", async () => {
    open("playback");
    const user = userEvent.setup();
    const lists = await openPlan(user);
    await user.click(within(lists).getByRole("button", { name: "Sunday Set A" }));
    await user.click(await within(lists).findByRole("button", { name: "Add song" }));
    const picker = await within(lists).findByRole("region", { name: "Add a song" });
    await user.click(within(picker).getAllByRole("button", { name: /^Add / })[0]!);
    await user.click(within(lists).getByRole("button", { name: "Save setlist" }));
    await waitFor(() => expect(within(lists).queryByRole("button", { name: "Save setlist" })).toBeNull());
    await user.click(within(lists).getByRole("button", { name: "Sunday Set A" }));
    await within(lists).findByRole("button", { name: "Save setlist" });
    expect(within(lists).queryByRole("region", { name: "Add a song" })).toBeNull();
  });

  it("a jump queued on a later section marks THAT section, and pressing it again sends nothing", async () => {
    const fake = open("playback");
    const user = userEvent.setup();
    fake.setTransport({ state: "playing", section_id: "verse-1", queue: [{ id: 1, type: "jump", by: "Ana", bars_left: 1, section_id: "chorus-1", at_sample: 1 }] });
    const transport = within(screen.getByRole("region", { name: "Transport" }));
    const chorus = await transport.findByRole("button", { name: "Jump to Chorus 1" });
    await waitFor(() => expect(chorus.closest("li")!.className).toContain("next"));
    expect(transport.getByRole("button", { name: "Jump to Verse 1" }).closest("li")!.className).not.toContain("next");
    await user.click(chorus);
    expect(fake.callsOf("jump")).toHaveLength(0);
  });
});

describe("Mix console", () => {
  it("the limiter meter cannot catch the mouse", () => {
    open("mix");
    const style = document.createElement("style");
    style.textContent = readFileSync("src/desk/desk.css", "utf8");
    document.head.appendChild(style);
    const meters = document.querySelectorAll(".meter");
    expect(meters.length).toBeGreaterThan(0);
    for (const m of meters) expect(getComputedStyle(m).pointerEvents).toBe("none");
    const gr = document.querySelector("div.gr")!;
    expect(getComputedStyle(gr).position).toBe("relative");
  });

  it("has strips for the stem groups, click and guide, and their faders set the musician's send", async () => {
    const fake = open("mix");
    const user = userEvent.setup();
    expect(screen.getByLabelText("Drums stem group")).toBeTruthy();
    expect(screen.getByLabelText("Guide strip")).toBeTruthy();
    const click = screen.getByLabelText("Click", { selector: "[role=slider]" });
    click.focus();
    await user.keyboard("{ArrowUp}");
    await waitFor(() => expect(fake.callsOf("setMixSend")[0]!.args).toEqual(["ana", "click", -5]));
    await user.click(within(screen.getByLabelText("Drums stem group")).getByRole("button", { name: "Mute Drums" }));
    await waitFor(() => expect(fake.callsOf("setMixMute")[0]!.args).toEqual(["ana", "grp:drums", true]));
  });

  it("Listen to the whole mix solos mix:<id> for the whole mix and shows it", async () => {
    const fake = open("mix");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Listen to Ana's whole mix" }));
    await waitFor(() => expect(fake.callsOf("setSolo")[0]!.args).toEqual(["mix:ana", null, true]));
    expect((await screen.findByTestId("listening")).textContent).toContain("Listening: Ana's whole mix");
    expect(screen.queryByRole("alert")).toBeNull();
  });
});

describe("Library", () => {
  it("a saved song opens in the editor through song.get, with the stem groups to pick from", async () => {
    const fake = open("library");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Edit Gentle Hill" }));
    await waitFor(() => expect(fake.callsOf("getSong")[0]!.args).toEqual(["gentle-hill"]));
    const editor = await screen.findByLabelText("Song editor");
    expect(editor.textContent).toContain("Edit: Gentle Hill");
    const group = within(editor).getByLabelText("Group of Drums") as HTMLSelectElement;
    expect(group.value).toBe("drums");
    expect(within(group).getByRole("option", { name: "Drums" })).toBeTruthy();
  });
});

describe("Routing on a small device", () => {
  it("shows the device's output count, flags rows that do not exist and one click patches a stereo house mix", async () => {
    const fake = open("routing", { smallDevice: true });
    const user = userEvent.setup();
    expect(screen.getByText(/This device has 2 outputs/)).toBeTruthy();
    expect(screen.getAllByText(/not on this device/).length).toBeGreaterThan(0);
    expect(within(screen.getByLabelText("Source of output 1")).getByRole("option", { name: "Stereo house mix" })).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Stereo house mix to outputs 1-2" }));
    await waitFor(() => expect(fake.backend.getSnapshot().state.patch.outputs).toEqual([{ out: 1, stereo: true, kind: "house", source: "house" }]));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryAllByText(/not on this device/)).toHaveLength(0);
  });

  it("each row shows its real sound, and Add output picks a free output that exists", async () => {
    const fake = open("routing");
    const user = userEvent.setup();
    expect((screen.getByLabelText("Source of output 2") as HTMLSelectElement).value).toBe("grp:percussion");
    expect(screen.getByText(/This device has 18 outputs/)).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Add output" }));
    await waitFor(() => expect(fake.backend.getSnapshot().state.patch.outputs.some((o) => o.out === 9)).toBe(true));
  });
});

describe("Sound card use", () => {
  const EXCLUSIVE = "Exclusive: lowest delay, other apps on this PC go silent";
  const SHARED = "Shared: other apps keep playing, a little more delay";

  it("FlexASIO offers exclusive or shared, and the choice is sent with the device", async () => {
    const fake = open("inputs", { flexasio: true });
    const user = userEvent.setup();
    const group = screen.getByRole("group", { name: "Sound card use" });
    expect(within(group).getAllByRole("radio")).toHaveLength(2);
    expect((within(group).getByRole("radio", { name: EXCLUSIVE }) as HTMLInputElement).checked).toBe(false);
    expect((within(group).getByRole("radio", { name: SHARED }) as HTMLInputElement).checked).toBe(false);
    expect(group.textContent).toContain("FlexASIO's own file decides");

    await user.click(within(group).getByRole("radio", { name: EXCLUSIVE }));
    await waitFor(() => expect(fake.callsOf("selectDevice")[0]!.args[0]).toMatchObject({ input_name: "FlexASIO", exclusive: true }));
    await waitFor(() => expect((within(group).getByRole("radio", { name: EXCLUSIVE }) as HTMLInputElement).checked).toBe(true));
    expect(within(group).queryByText(/FlexASIO's own file decides/)).toBeNull();

    await user.click(within(group).getByRole("radio", { name: SHARED }));
    await waitFor(() => expect(fake.callsOf("selectDevice")[1]!.args[0]).toMatchObject({ input_name: "FlexASIO", exclusive: false }));
    await waitFor(() => expect((within(group).getByRole("radio", { name: SHARED }) as HTMLInputElement).checked).toBe(true));
  });

  it("another ASIO driver has no choice, and a WASAPI endpoint says it is shared only", () => {
    open("inputs");
    expect(screen.queryByRole("group", { name: "Sound card use" })).toBeNull();
    expect(screen.queryByText("Shared (this driver cannot run exclusive).")).toBeNull();
    cleanup();
    open("inputs", { smallDevice: true });
    expect(screen.getByText("Shared (this driver cannot run exclusive).")).toBeTruthy();
    expect(screen.queryByRole("group", { name: "Sound card use" })).toBeNull();
  });
});

describe("Inputs", () => {
  it("ticking Stereo on input 1 takes input 2 into the pair and the engine accepts it", async () => {
    const fake = open("inputs");
    const user = userEvent.setup();
    await user.click(screen.getByLabelText("Stereo input 1"));
    await waitFor(() => expect(fake.backend.getSnapshot().state.patch.inputs[0]!.stereo).toBe(true));
    expect(fake.backend.getSnapshot().state.patch.inputs.some((i) => i.in === 2)).toBe(false);
    expect(screen.queryByRole("alert")).toBeNull();
  });
});

describe("Join address", () => {
  it("Network check shows the plain address and the picker sets the address phones use", async () => {
    const fake = open("network");
    const user = userEvent.setup();
    expect(screen.getByText("http://stage-pc.local:8842")).toBeTruthy();
    await user.selectOptions(screen.getByLabelText("Address phones use"), "100.64.0.5");
    await waitFor(() => expect(fake.callsOf("setJoinHost")[0]!.args).toEqual(["100.64.0.5"]));
    expect(await screen.findByText("http://100.64.0.5:8842")).toBeTruthy();
  });

  it("the Musicians join card has the same picker", async () => {
    const fake = open("musicians");
    const user = userEvent.setup();
    await user.selectOptions(screen.getByLabelText("Address phones use"), "100.64.0.5");
    await waitFor(() => expect(fake.callsOf("setJoinHost")).toHaveLength(1));
    await waitFor(() => expect(screen.getByTestId("join-url").textContent).toBe("http://100.64.0.5:8842"));
  });
});
