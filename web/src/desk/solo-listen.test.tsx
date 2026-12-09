// @vitest-environment jsdom
// Solo (solo.set) plays only on a listen output (ROUTING section 2). With none, the Mix page says so where Solo is
// pressed and offers the one-click fix; with no free stereo pair it sends the engineer to the Routing page.
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(cleanup);
const open = (opts: Parameters<typeof createFakeDesk>[0] = {}) => {
  const fake = createFakeDesk(opts);
  render(<App backend={fake.backend} initialPage="mix" />);
  return fake;
};

const NONE = "Solo has nowhere to play: no output is set to listen (the PC headphones).";
const NO_PAIR = "Free two outputs on the Routing page for listening.";

describe("Solo with no listen output", () => {
  it("says Solo cannot be heard, and one click adds a stereo listen output on the first free pair", async () => {
    const fake = open({ noListen: true });
    const user = userEvent.setup();
    expect(await screen.findByText(NONE)).toBeTruthy();
    const before = fake.backend.getSnapshot().state.patch.outputs;
    // outputs 1-8 carry the house groups, so 9-10 is the first free pair
    await user.click(screen.getByRole("button", { name: "Listen on outputs 9-10" }));
    await waitFor(() => expect(fake.callsOf("setRouting")).toHaveLength(1));
    const sent = fake.callsOf("setRouting")[0]!.args[0] as { outputs: unknown[] };
    expect(sent.outputs).toEqual([...before, { out: 9, stereo: true, kind: "listen", source: "solo" }]);
    await waitFor(() => expect(screen.queryByText(NONE)).toBeNull());
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("says nothing when a listen output already exists", () => {
    open();
    expect(screen.queryByText(NONE)).toBeNull();
    expect(screen.queryByText(NO_PAIR)).toBeNull();
    expect(screen.queryByRole("button", { name: /^Listen on outputs/ })).toBeNull();
  });

  it("with no free stereo pair it says so and opens the Routing page", async () => {
    open({ noListen: true, smallDevice: true });
    const user = userEvent.setup();
    expect(await screen.findByText(NO_PAIR)).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Listen on outputs/ })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Open Routing" }));
    await waitFor(() => expect(screen.getByText(/This device has 2 outputs/)).toBeTruthy());
  });
});
