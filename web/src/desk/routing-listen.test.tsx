// @vitest-environment jsdom
// "Your headphones (Listen)" on an output (CORE-API section 11, the Desk bullet): with a free neighbour the headphones
// move there as one stereo listen output and older listen rows go; without one nothing is sent and the row says why.
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(cleanup);
const open = () => {
  const fake = createFakeDesk();
  render(<App backend={fake.backend} initialPage="routing" />);
  return fake;
};

describe("Listen on the Routing page", () => {
  it("moves the headphones to a free pair as one stereo listen output, and the old pair goes", async () => {
    const fake = open();
    const user = userEvent.setup();
    const before = fake.backend.getSnapshot().state.patch.outputs;
    // the fake's device has 18 outputs; the patch has the house on 1-8 and the headphones on 17-18
    expect(before.some((o) => o.kind === "listen" && o.out === 17)).toBe(true);
    // output 9 carries nothing, so output 8 has a free neighbour
    await user.selectOptions(screen.getByLabelText("Kind of output 8"), "listen");
    await waitFor(() => expect(fake.callsOf("setRouting")).toHaveLength(1));
    const sent = fake.callsOf("setRouting")[0]!.args[0] as { outputs: { out: number; stereo: boolean; kind: string; source: string }[] };
    expect(sent.outputs.filter((o) => o.kind === "listen")).toEqual([{ out: 8, stereo: true, kind: "listen", source: "solo" }]);
    // the row now shows the pair
    await waitFor(() => expect((screen.getByLabelText("Stereo output 8") as HTMLInputElement).checked).toBe(true));
    expect(screen.getByLabelText("Kind of output 8").closest("tr")!.textContent).toContain("with 9");
  });

  it("says why when the next output is used, and sends nothing", async () => {
    const fake = open();
    const user = userEvent.setup();
    // output 8 is the house, so 7 has no free neighbour
    await user.selectOptions(screen.getByLabelText("Kind of output 7"), "listen");
    expect(await screen.findByText("Your headphones need two outputs side by side: output 8 is used by the house.")).toBeTruthy();
    expect(fake.callsOf("setRouting")).toHaveLength(0);
    expect((screen.getByLabelText("Kind of output 7") as HTMLSelectElement).value).toBe("house");
    expect(fake.backend.getSnapshot().state.patch.outputs.filter((o) => o.kind === "listen").map((o) => o.out)).toEqual([17]);
  });
});
