// Browser tests of the embedded web page. See browser-tests/README.md.

import { defineConfig, devices } from "@playwright/test";

const executablePath = process.env.OPENBOARD_CHROMIUM;

export default defineConfig({
  testDir: "browser-tests",
  forbidOnly: Boolean(process.env.CI),
  retries: 0,
  reporter: process.env.CI ? [["list"], ["html", { open: "never" }]] : "list",
  use: {
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
  },
  projects: [
    {
      name: "chromium",
      use: {
        ...devices["Desktop Chrome"],
        deviceScaleFactor: 2,
        launchOptions: executablePath ? { executablePath } : {},
      },
    },
  ],
});
