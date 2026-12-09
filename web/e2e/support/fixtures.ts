import { test as base, expect } from "@playwright/test";

/** the real server's plain-HTTP door, set by global-setup */
export const env = {
  get base() { return process.env.WL_BASE!; },
  get lanBase() { return process.env.WL_LAN_BASE!; },
  get password() { return process.env.WL_PASSWORD!; },
  get songFolder() { return process.env.WL_SONG_FOLDER!; },
};

export const test = base.extend({
  baseURL: async ({}, use) => { await use(env.base); },
});
export { expect };
