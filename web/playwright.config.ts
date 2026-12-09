import { defineConfig } from "@playwright/test";

// Real-server E2E: global-setup starts the built wedgeless.exe (--device null) and web/dist; nothing is built here.
const common = { browserName: "chromium" as const, launchOptions: { args: ["--autoplay-policy=no-user-gesture-required"] } };

export default defineConfig({
  testDir: "./e2e",
  globalSetup: "./e2e/support/global-setup.ts",
  workers: 1,
  fullyParallel: false,
  timeout: 40_000,
  expect: { timeout: 8_000 },
  reporter: "list",
  projects: [
    { name: "desk", testMatch: "desk.spec.ts", use: { ...common, actionTimeout: 8_000, viewport: { width: 1280, height: 720 } } },
    { name: "phone", testMatch: "phone.spec.ts", use: { ...common, actionTimeout: 8_000, viewport: { width: 390, height: 844 } } },
    { name: "sunday", testMatch: "sunday.spec.ts", use: { ...common, actionTimeout: 8_000, viewport: { width: 390, height: 844 } } },
    { name: "player", testMatch: "player.spec.ts", use: { ...common, actionTimeout: 8_000, viewport: { width: 390, height: 844 } } },
  ],
});
