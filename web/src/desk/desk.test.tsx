// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(() => { cleanup(); localStorage.clear(); });
const open = (page: string, opts?: Parameters<typeof createFakeDesk>[0]) => {
  const fake = createFakeDesk(opts);
  render(<App backend={fake.backend} initialPage={page} />);
  return fake;
};

describe("The menu", () => {
  it("shrinks to icons and opens again on every page, and the choice is remembered", async () => {
    const user = userEvent.setup();
    const slim = () => screen.getByRole("navigation", { name: "Pages" }).closest(".app")!.classList.contains("slim");
    const to = (page: string) => user.click(screen.getByRole("button", { name: page }));
    open("musicians");
    expect(slim()).toBe(false);
    await user.click(screen.getByRole("button", { name: "Shrink the menu" }));
    expect(slim()).toBe(true);
    await to("Library");
    expect(slim()).toBe(true);
    cleanup();
    open("start");
    expect(slim()).toBe(true);
    await user.click(screen.getByRole("button", { name: "Expand the menu" }));
    expect(slim()).toBe(false);
    await to("Playback"); // a chosen menu stays as it is on the show screen too
    expect(slim()).toBe(false);
  });

  it("before any choice it is icons only where the page needs the width", async () => {
    const user = userEvent.setup();
    open("playback");
    const app = screen.getByRole("navigation", { name: "Pages" }).closest(".app")!;
    expect(app.classList.contains("slim")).toBe(true);
    await user.click(screen.getByRole("button", { name: "Library" }));
    expect(app.classList.contains("slim")).toBe(false);
  });
});

describe("Fade all ears", () => {
  it("the always-visible button and Esc both fade, and the button then brings ears back", async () => {
    const fake = open("musicians");
    const user = userEvent.setup();
    await user.click(screen.getByTestId("panic"));
    await waitFor(() => expect(fake.callsOf("fadeAllEars")).toHaveLength(1));
    expect(await screen.findByText("Bring ears back")).toBeTruthy();
    await user.click(screen.getByTestId("panic"));
    await waitFor(() => expect(fake.callsOf("unfadeAllEars")).toHaveLength(1));
    await user.keyboard("{Escape}");
    await waitFor(() => expect(fake.callsOf("fadeAllEars")).toHaveLength(2));
  });
});

describe("An alert from the engine", () => {
  it("stays until it is dismissed, and a newer one shows again", async () => {
    const fake = createFakeDesk();
    fake.backend.getSnapshot().alerts = [{ type: "alert", level: "warn", text: "The saved routing did not fit" } as never];
    render(<App backend={fake.backend} initialPage="musicians" />);
    const user = userEvent.setup();
    await user.click(await screen.findByRole("button", { name: "Dismiss the alert" }));
    expect(screen.queryByText("The saved routing did not fit")).toBeNull();
    const snap = fake.backend.getSnapshot();
    snap.alerts = [...snap.alerts, { type: "alert", level: "warn", text: "A second thing" } as never];
    await fake.backend.api.setStageLock(false); // any call the engine echoes back with a fresh snapshot
    expect(await screen.findByText("A second thing")).toBeTruthy();
  });
});

describe("Add musician", () => {
  it("Role goes back to Musician after a musician is added", async () => {
    const fake = open("musicians");
    const user = userEvent.setup();
    const form = screen.getByLabelText("Add musician");
    await user.selectOptions(within(form).getByLabelText("Role"), "leader");
    await user.type(within(form).getByLabelText("Name"), "Bea");
    await user.click(within(form).getByRole("button", { name: "Add musician" }));
    await waitFor(() => expect(fake.callsOf("addMusician")[0]!.args).toEqual(["Bea", "leader"]));
    await waitFor(() => expect((within(form).getByLabelText("Role") as HTMLSelectElement).value).toBe("musician"));
    expect((within(form).getByLabelText("Name") as HTMLInputElement).value).toBe("");
  });
});

describe("Release a musician", () => {
  it("asks first: the first press only asks, the second frees the seat", async () => {
    const fake = open("musicians");
    const user = userEvent.setup();
    const card = await screen.findByLabelText("Ana");
    await user.click(within(card).getByRole("button", { name: "Release" }));
    expect(fake.callsOf("releaseMusician")).toHaveLength(0);
    await user.click(within(card).getByRole("button", { name: "Really release" }));
    await waitFor(() => expect(fake.callsOf("releaseMusician")[0]!.args).toEqual(["ana"]));
  });
});

describe("Esc with a dialog open", () => {
  it("closes the house confirm like Cancel and does not fade the ears", async () => {
    const fake = open("routing");
    const user = userEvent.setup();
    await user.selectOptions(screen.getByLabelText("Source of output 1"), "click");
    await screen.findByRole("dialog");
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(fake.callsOf("confirmRouting")).toHaveLength(0);
    expect(fake.callsOf("fadeAllEars")).toHaveLength(0);
    expect(fake.backend.getSnapshot().state.patch.outputs[0]!.source).toBe("grp:drums");
  });
});

describe("Routing confirm", () => {
  it("click on a house output asks first and only routing.confirm applies it", async () => {
    const fake = open("routing");
    const user = userEvent.setup();
    await user.selectOptions(screen.getByLabelText("Source of output 1"), "click");
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("Output 1");
    expect(fake.backend.getSnapshot().state.patch.outputs[0]!.source).toBe("grp:drums");
    expect(fake.callsOf("confirmRouting")).toHaveLength(0);
    await user.click(within(dialog).getByText("Confirm and apply"));
    await waitFor(() => expect(fake.callsOf("confirmRouting")).toHaveLength(1));
    const patch = fake.backend.getSnapshot().state.patch;
    expect(patch.outputs[0]!.source).toBe("click");
    expect(patch.confirmed?.[0]).toMatchObject({ out: 1, source: "click" });
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("Song save", () => {
  it("a stem with no role shows needs_review and the song is not saved", async () => {
    const fake = open("library");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Choose a folder" }));
    await user.click(await screen.findByRole("button", { name: "Open C:/Users/sample/Music" }));
    await user.click(await screen.findByRole("button", { name: "Import New Song" }));
    await screen.findByLabelText("Song editor");
    expect(screen.getByTestId("review-banner").textContent).toContain("1 stem");
    await user.click(screen.getByText("Save song"));
    const alert = await screen.findByRole("alert");
    expect(alert.getAttribute("data-code")).toBe("needs_review");
    expect(fake.backend.getSnapshot().catalog.songs.some((s) => s.id === "new-song")).toBe(false);
    await user.selectOptions(screen.getByLabelText("Role of CL"), "guitar");
    await user.click(screen.getByText("Save song"));
    await waitFor(() => expect(fake.backend.getSnapshot().catalog.songs.some((s) => s.id === "new-song")).toBe(true));
  });
});

describe("Join card", () => {
  it("draws a QR code of the join address", async () => {
    open("musicians");
    const qr = await screen.findByTestId("join-qr");
    await waitFor(() => expect(qr.querySelector("svg")).not.toBeNull());
    expect(qr.getAttribute("aria-label")).toContain("http://stage-pc.local:8842");
  });

  it("shows the plain address and the band password, and Change password sends settings.set", async () => {
    const fake = open("musicians");
    const user = userEvent.setup();
    expect((await screen.findByTestId("join-url")).textContent).toBe("http://stage-pc.local:8842");
    expect(screen.getByTestId("band-password").textContent).toBe("grace42");
    await user.type(screen.getByLabelText("New band password"), "Praise77");
    await user.click(screen.getByRole("button", { name: "Change password" }));
    await waitFor(() => expect(fake.callsOf("setBandPassword")[0]!.args).toEqual(["Praise77"]));
    await waitFor(() => expect(screen.getByTestId("band-password").textContent).toBe("Praise77"));
  });
});

describe("Tone and default mix", () => {
  it("the tone buttons set the musician's tone and the default button saves the mix as that musician's default", async () => {
    const fake = open("mix");
    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "brighter" }));
    await waitFor(() => expect(fake.callsOf("setMixTone")[0]!.args).toEqual(["ana", "brighter"]));
    expect(fake.backend.getSnapshot().state.mixes.ana!.tone).toBe("brighter");
    await user.click(screen.getByRole("button", { name: "Save as Ana's default" }));
    await waitFor(() => expect(fake.callsOf("setMixDefault")[0]!.args).toEqual(["ana"]));
  });
});

describe("Solo", () => {
  it("highlights the strip and shows the Listening banner until cleared", async () => {
    const fake = open("mix");
    const user = userEvent.setup();
    await user.click(screen.getByLabelText("Solo Snare"));
    const banner = await screen.findByTestId("listening");
    expect(banner.textContent).toContain("Listening: Snare in Ana's mix");
    expect(screen.getByLabelText("Channel 2 Snare").className).toContain("solo");
    expect(fake.callsOf("setSolo")[0]!.args).toEqual(["in:2", "ana", true]);
    await user.click(screen.getByText("Clear solo"));
    await waitFor(() => expect(screen.queryByTestId("listening")).toBeNull());
  });
});

describe("A musician who starts listening", () => {
  it("shows a short notice at once and takes it away by itself, but not for who was already listening on load", async () => {
    const fake = open("mix");
    await screen.findByRole("slider", { name: "Kick" });
    expect(screen.queryByText(/is listening$/)).toBeNull(); // Ana and Ben were already listening when the desk opened
    const state = fake.backend.getSnapshot().state;
    state.musicians = state.musicians.map((m) => (m.id === "caio" ? { ...m, joined: true } : m));
    await fake.backend.api.setStageLock(false); // any call the engine echoes back with a fresh snapshot
    expect(await screen.findByText("Caio is listening")).toBeTruthy();
    await waitFor(() => expect(screen.queryByText("Caio is listening")).toBeNull(), { timeout: 6000 });
  }, 10_000);
});

describe("Console fader", () => {
  it("a tap does not jump the level, a drag moves it relative to the grab", async () => {
    const fake = open("mix");
    const fader = screen.getByLabelText("Snare", { selector: "[role=slider]" });
    const before = fader.getAttribute("aria-valuenow");
    fireEvent.pointerDown(fader, { clientY: 100, pointerId: 1 });
    fireEvent.pointerUp(fader, { clientY: 100, pointerId: 1 });
    expect(fader.getAttribute("aria-valuenow")).toBe(before);
    expect(fake.callsOf("setMixSend")).toHaveLength(0);
    fireEvent.pointerDown(fader, { clientY: 300, pointerId: 1 });
    fireEvent.pointerMove(fader, { clientY: 250, pointerId: 1 });
    fireEvent.pointerUp(fader, { clientY: 250, pointerId: 1 });
    await waitFor(() => expect(fake.callsOf("setMixSend").length).toBeGreaterThan(0));
    expect(Number(fader.getAttribute("aria-valuenow"))).toBeGreaterThan(Number(before));
  });
});

describe("Windows default device", () => {
  it("choosing it sends the same selectDevice call as any device", async () => {
    const fake = open("inputs");
    const user = userEvent.setup();
    await user.selectOptions(screen.getByLabelText("Device"), "Windows default (this PC, for practice)");
    await waitFor(() => expect(fake.callsOf("selectDevice")[0]!.args[0]).toEqual({
      driver: "wasapi", input_name: "Windows default", output_name: "Windows default", block: 128, exclusive: null,
    }));
  });

  it("the practice line names the endpoint that runs", () => {
    open("inputs", { winDefault: true, deviceStatus: { opened: "Speakers (Realtek Audio)" } });
    expect(screen.getByText(/For practice at this PC: plays on Speakers \(Realtek Audio\)/)).toBeTruthy();
  });

  it("when the device does not run, its message replaces the old words on Inputs and Get ready", async () => {
    const message = "The mixer cannot run at 48 kHz. Change its rate in its control panel";
    const fake = open("inputs", { deviceStatus: { ok: false, reason: "rate", message } });
    expect(screen.getByText(message + ". One device carries the inputs and the outputs.")).toBeTruthy();
    await userEvent.setup().click(screen.getByRole("button", { name: "Get ready" }));
    expect(screen.getByText(message)).toBeTruthy();
    expect(screen.queryByText("No working audio device. Pick the desk's USB card.")).toBeNull();
  });

  it("a device with no inputs: the chip says Sound ready, no inputs, and Get ready names the tracks only", async () => {
    const fake = open("inputs", { winDefault: true });
    expect(screen.getByText("Sound ready, no inputs")).toBeTruthy();
    expect(screen.getByText("The device is running.")).toBeTruthy();
    expect(screen.queryByText(/One device carries/)).toBeNull();
    await userEvent.setup().click(screen.getByRole("button", { name: "Get ready" }));
    expect(screen.getByText("Windows default: 0 inputs, 2 outputs. No inputs: musicians hear the tracks only.")).toBeTruthy();
  });

  it("an old server without message and opened still renders", () => {
    open("inputs");
    expect(screen.getByText(/The device is running at 48 kHz\./)).toBeTruthy();
    expect(screen.getByText("Desk input ready")).toBeTruthy();
    expect(screen.queryByText(/For practice at this PC/)).toBeNull();
  });
});
