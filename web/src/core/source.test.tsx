// @vitest-environment jsdom
import { createElement } from "react";
import { afterEach, describe, expect, it } from "vitest";
import { cleanup, render, screen } from "@testing-library/react";
import { App as DeskApp } from "../desk/App";
import { createFakeDesk } from "../desk/fake";
import { App as PhoneApp } from "../phone/App";
import { createFakeSession } from "../phone/fake";
import { SOURCE_URL } from "./source";

afterEach(cleanup);

// AGPL-3.0 section 13: every person who uses the apps over the network is offered the source code.
describe("the source code offer", () => {
  it("is on the desk, beside the menu", () => {
    render(createElement(DeskApp, { backend: createFakeDesk().backend, initialPage: "musicians" }));
    const link = screen.getAllByRole("link").find((a) => a.getAttribute("href") === SOURCE_URL);
    expect(link).toBeTruthy();
    expect(link!.textContent).toContain("AGPL-3.0");
  });

  it("is on the phone's join screen", () => {
    render(createElement(PhoneApp, { session: createFakeSession() }));
    const link = screen.getByRole("link", { name: "Source code" });
    expect(link.getAttribute("href")).toBe(SOURCE_URL);
  });
});
