// @vitest-environment jsdom
// The Sunday walk (docs/research/17-sunday-stories.md, section F item 14): the phone's leader unlock was an icon with
// no word, so nobody found it. The button says "Leader" and keeps its accessible name.
import { afterEach, describe, expect, it } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { App } from "./App";
import { createFakeSession } from "./fake";
import type { FakeOptions } from "./fake";

afterEach(() => { cleanup(); });

async function listening(opts: FakeOptions = {}) {
  const session = createFakeSession(opts);
  render(<App session={session} />);
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
  await screen.findByRole("button", { name: "Settings" });
  return session;
}

describe("the phone's leader button", () => {
  it("shows the word Leader beside the icon and keeps its accessible name", async () => {
    await listening({ role: "leader" });
    const btn = screen.getByRole("button", { name: "Leader controls" });
    expect(btn.textContent).toContain("Leader");
  });
});
