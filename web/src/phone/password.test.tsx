// @vitest-environment jsdom
import { createElement } from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { App } from "./App";
import { createFakeSession } from "./fake";

afterEach(cleanup);

const start = async () => {
  fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Start listening" })); });
};

describe("band password on the phone join screen", () => {
  it("asks for the password when the server refuses it, then remembers the typed one for the next join", async () => {
    const session = createFakeSession({ bandPassword: "grace42", storedPassword: "old" });
    render(createElement(App, { session }));
    expect(screen.queryByLabelText("Band password")).toBeNull();
    await start();
    expect((await screen.findByRole("alert")).textContent).toBe("That band password is not right. Ask the engineer for it.");
    // a refused password may mean the wrong band: the way to another server is opened for the person
    expect(screen.getByText("Wrong band? Connect to another server")).toBeTruthy();
    expect(screen.getByRole("button", { name: /Scan QR code/ })).toBeTruthy();
    fireEvent.change(screen.getByLabelText("Band password"), { target: { value: "grace42" } });
    await start();
    await screen.findByRole("button", { name: "Settings" });
    expect(session.getBandPassword()).toBe("grace42");
    cleanup();
    session.calls.length = 0;
    render(createElement(App, { session })); // the next visit: nothing to type
    expect(screen.queryByLabelText("Band password")).toBeNull();
    await start();
    await screen.findByRole("button", { name: "Settings" });
    expect(session.calls).toContain('join("ana")');
  });

  it("asks for it on the first join, when nothing is remembered", () => {
    render(createElement(App, { session: createFakeSession() }));
    // one decision at a time: the name first, then the password beside the Start button
    expect(screen.queryByLabelText("Band password")).toBeNull();
    fireEvent.click(screen.getByRole("radio", { name: /Ana/ }));
    expect(screen.getByLabelText("Band password")).toBeTruthy();
  });
});
