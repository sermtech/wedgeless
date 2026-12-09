// @vitest-environment jsdom
import { createElement } from "react";
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen, within } from "@testing-library/react";
import { App } from "./App";
import { createFakeSession } from "./fake";

afterEach(cleanup);

describe("the join screen's tips", () => {
  it("recommends Brave with background play, so the sound goes on with the screen off", () => {
    render(createElement(App, { session: createFakeSession() }));
    const tips = within(screen.getByRole("list", { name: "Before you start" }));
    expect(tips.getByText(/Use Brave with background play on/).textContent).toContain("keep the screen on");
  });
});
