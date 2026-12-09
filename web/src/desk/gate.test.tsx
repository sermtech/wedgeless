// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { DeskGate } from "./Gate";
import { createFakeDesk } from "./fake";
import { App } from "./App";
import { createMockCore } from "../core/mock";
import { ServerError } from "../core/ws-client";
import type { Core } from "../core/types";

afterEach(cleanup);

/** a mock engine that welcomes this page without a role until the right PIN comes */
function remoteCore(pinError?: { code: "pin_wrong" | "pin_locked"; message: string }) {
  const mock = createMockCore();
  let pinned = false;
  const pins: string[] = [];
  // the engine's state carries library_groups (CORE-API section 11); the core mock does not send it yet
  const withGroups = <T,>(s: T): T => (s && typeof s === "object" && "group_levels" in s
    ? { ...s, library_groups: Object.keys((s as { group_levels: object }).group_levels).map((id) => ({ id, name: id })) } : s);
  const core: Core = {
    ...mock,
    getState: () => withGroups(mock.getState()),
    onState: (cb) => mock.onState((s) => cb(withGroups(s))),
    open: async () => {
      const w = await mock.open();
      return pinned ? w : { ...w, role: null };
    },
    pin: async (role, pin) => {
      pins.push(role + ":" + pin);
      if (pinError) throw new ServerError({ v: 1, type: "error", re: 1, ...pinError });
      if (pin !== "123456") throw new ServerError({ v: 1, type: "error", re: 1, code: "pin_wrong", message: "Wrong PIN" });
      pinned = true;
      return mock.open();
    },
  };
  return { core, pins };
}

describe("Desk opened away from the PC", () => {
  it("a welcome without the engineer role shows the Engineer PIN screen, and the right PIN opens the desk", async () => {
    const { core, pins } = remoteCore();
    render(<DeskGate core={core} />);
    await screen.findByRole("form", { name: "Engineer PIN" });
    const user = userEvent.setup();
    await user.type(screen.getByLabelText("PIN"), "111111");
    await user.click(screen.getByText("Open the desk"));
    expect((await screen.findByRole("alert")).textContent).toContain("Wrong PIN");
    await user.clear(screen.getByLabelText("PIN"));
    await user.type(screen.getByLabelText("PIN"), "123456");
    await user.click(screen.getByText("Open the desk"));
    await screen.findByRole("heading", { level: 1, name: "Get ready" });
    expect(pins).toEqual(["engineer:111111", "engineer:123456"]);
  });

  it("pin_locked tells the user to wait", async () => {
    const { core } = remoteCore({ code: "pin_locked", message: "locked" });
    render(<DeskGate core={core} />);
    const user = userEvent.setup();
    await user.type(await screen.findByLabelText("PIN"), "123456");
    await user.click(screen.getByText("Open the desk"));
    expect((await screen.findByRole("alert")).textContent).toContain("Wait 5 minutes");
  });
});

describe("Effect sends on load", () => {
  it("fx_sends from the engineer state fill the channel inspector's sends", async () => {
    const fake = createFakeDesk();
    fake.backend.getSnapshot().state.fx_sends = { "2": { reverb: -12, delay: -18.5 } };
    render(<App backend={fake.backend} initialPage="mix" />);
    const user = userEvent.setup();
    await user.click(screen.getByLabelText("Snare Cut settings"));
    await user.click(await screen.findByRole("tab", { name: "Sends" }));
    await waitFor(() => expect((screen.getByLabelText(/Reverb send/) as HTMLInputElement).value).toBe("-12"));
    expect((screen.getByLabelText(/Delay send/) as HTMLInputElement).value).toBe("-18.5");
  });
});
