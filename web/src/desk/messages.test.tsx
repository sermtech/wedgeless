// @vitest-environment jsdom
// Message the band from the desk (CORE-API 11, entry "2026-11-27 Sunday wave 3"): a ready-made text goes to the
// musician picked in "To", and the message_seen push puts "Seen by <name>" under that message.
import { createElement } from "react";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { App } from "./App";
import { createFakeDesk } from "./fake";

afterEach(cleanup);

/** the desk with its message dialog open, from the button in the top bar */
async function openMessages() {
  const fake = createFakeDesk();
  render(createElement(App, { backend: fake.backend }));
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "Message the band" }));
  const dialog = await screen.findByRole("dialog", { name: "Message the band" });
  return { fake, user, dialog };
}

describe("Message the band from the desk", () => {
  it("a ready-made press sends that text to the musician picked in To", async () => {
    const { fake, user, dialog } = await openMessages();
    await user.selectOptions(within(dialog).getByLabelText("To"), "ben");
    await user.click(within(dialog).getByRole("button", { name: "Chorus again" }));
    expect((within(dialog).getByLabelText("Your message") as HTMLInputElement).value).toBe("Chorus again");
    await user.click(within(dialog).getByRole("button", { name: "Send" }));
    await waitFor(() => expect(fake.callsOf("sendMessage")[0]?.args).toEqual(["ben", "Chorus again"]));
    expect(within(dialog).getByText("Sent to Ben")).toBeTruthy();
  });

  it("a message_seen push shows Seen by the musician who saw it", async () => {
    const { fake, user, dialog } = await openMessages();
    await user.selectOptions(within(dialog).getByLabelText("To"), "ben");
    await user.click(within(dialog).getByRole("button", { name: "Watch me" }));
    await user.click(within(dialog).getByRole("button", { name: "Send" }));
    await waitFor(() => expect(fake.callsOf("sendMessage").length).toBe(1));
    act(() => fake.emitMessageSeen({ message_id: "m-1", musician_id: "ben" }));
    expect(within(dialog).getByText("Seen by Ben")).toBeTruthy();
  });
});
