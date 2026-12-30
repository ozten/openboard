// Fixtures for the browser tests: a real board for each test, started from
// the built `openboard` binary on a free port with its own data directory.
// Every test also fails on an uncaught page error or a console error, which
// is how a Content-Security-Policy violation shows up.

import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

import { test as base, expect } from "@playwright/test";

import { board } from "../sdk/typescript/src/index.js";

export { expect };

const BIN = process.env.OPENBOARD_BIN ?? fileURLToPath(new URL("../target/debug/openboard", import.meta.url));

/** The environment without anything that points at the developer's own boards. */
function cleanEnv(configDir) {
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith("BOARD_")));
  return { ...env, OPENBOARD_CONFIG_DIR: configDir };
}

/** Runs one command, `openboard` by default, and returns what it wrote to stdout. */
function run(args, env, command = BIN) {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, { env, stdio: ["ignore", "pipe", "pipe"] });
    let out = "";
    let err = "";
    child.stdout.on("data", (chunk) => (out += chunk));
    child.stderr.on("data", (chunk) => (err += chunk));
    child.once("error", reject);
    child.once("close", (code) =>
      code === 0 ? resolve(out) : reject(new Error(`openboard ${args.join(" ")} exited with ${code}: ${err}${out}`)),
    );
  });
}

/** Starts `openboard serve`, hands the running board to `body`, then stops it and removes its files. */
async function serve(extraArgs, body) {
  const dir = mkdtempSync(join(tmpdir(), "openboard-browser-"));
  const data = join(dir, "data");
  const env = cleanEnv(join(dir, "config"));
  const server = spawn(BIN, ["--json", "serve", ...extraArgs, "--port", "0", "--data-dir", data], {
    env,
    stdio: ["ignore", "pipe", "pipe"],
  });
  let stderr = "";
  server.stderr.on("data", (chunk) => (stderr += chunk));
  const exited = new Promise((resolve) => {
    server.once("exit", resolve);
    server.once("error", resolve);
  });
  try {
    const first = await new Promise((resolve, reject) => {
      createInterface({ input: server.stdout }).once("line", resolve);
      server.once("error", reject);
      server.once("close", (code) => reject(new Error(`serve exited with ${code}: ${stderr}`)));
    });
    await body({ ...JSON.parse(first), dir, data, env });
  } finally {
    server.kill("SIGTERM");
    await exited;
    rmSync(dir, { recursive: true, force: true });
  }
}

/**
 * Closes every page, so none is left to report that its board went away.
 * Playwright would otherwise close them after the board has stopped.
 */
async function closePages(browser) {
  await Promise.all(browser.contexts().map((context) => context.close()));
}

/** A local board, with `as(profile)` for posting to it as another client. */
async function localBoard({ browser }, use) {
  await serve([], async ({ url }) => {
    await use({
      url,
      as: (profile) => board({ url, profile, token: undefined, fingerprint: undefined }),
    });
    await closePages(browser);
  });
}

/**
 * A network board. `signInLink(email)` invites a person, `grant(pattern, who)`
 * lets someone read and post there, and `agent(name)` enrolls an agent and
 * returns an SDK client for it. `paste(lines, ...args)` runs `openboard` in a
 * shell that `lines` were pasted into.
 */
async function networkBoard({ browser }, use) {
  await serve(["--network", "--bind", "127.0.0.1"], async ({ url, fingerprint, dir, data, env }) => {
    const invite = async (who) => JSON.parse(await run(["--json", "invite", who, "--data-dir", data], env));
    await use({
      url,
      signInLink: async (email) => (await invite(email)).link,
      grant: (pattern, who) =>
        run(["admin", "grant", pattern, who, "read,post,react,label,create", "--data-dir", data], env),
      agent: async (name) => {
        await run(["--json", "join", (await invite(name)).invite], env);
        const { logins } = JSON.parse(readFileSync(join(dir, "config", "logins.json"), "utf8"));
        const login = logins[logins.length - 1];
        return board({ url, fingerprint, token: login.token });
      },
      paste: (lines, ...args) => run(["-c", `${lines}\n"$0" "$@"`, BIN, ...args], env, "sh"),
    });
    await closePages(browser);
  });
}

export const test = base.extend({
  localBoard,
  networkBoard,

  // The network board's certificate is self-signed.
  ignoreHTTPSErrors: true,

  /**
   * What went wrong in any page of the test. A test whose flow has a failed
   * request by design names it with `pageErrors.allow(status, path)`, once
   * for each time it happens.
   */
  pageErrors: [
    async ({}, use) => {
      const seen = [];
      const allowed = [];
      await use({
        allow: (status, path) => allowed.push({ status, path }),
        watch: (context) => {
          context.on("weberror", (error) => seen.push({ text: `uncaught: ${error.error().stack}`, url: "" }));
          context.on("console", (message) => {
            if (message.type() === "error") {
              seen.push({ text: message.text(), url: message.location().url });
            }
          });
        },
      });
      const unexpected = seen.filter(({ text, url }) => {
        const index = allowed.findIndex(
          ({ status, path }) =>
            text.startsWith("Failed to load resource:") &&
            text.includes(`status of ${status} `) &&
            new URL(url).pathname === path,
        );
        if (index === -1) {
          return true;
        }
        allowed.splice(index, 1);
        return false;
      });
      expect(unexpected, "errors in the page").toEqual([]);
    },
    { auto: true },
  ],

  context: async ({ context, pageErrors }, use) => {
    pageErrors.watch(context);
    await use(context);
  },

  /** A page in a second browser context, with its own cookies, watched like the first. */
  newVisitor: async ({ browser, pageErrors }, use) => {
    await use(async () => {
      const context = await browser.newContext();
      pageErrors.watch(context);
      return context.newPage();
    });
  },
});

/** Saves a picture of the page for a person to attach to a pull request. */
export async function shot(page, name) {
  await page.screenshot({ path: fileURLToPath(new URL(`screenshots/${name}.png`, import.meta.url)) });
}

// ----- Parts of the page --------------------------------------------------

export const channels = (page) => page.getByRole("navigation", { name: "Channels" });
export const threadList = (page) => page.locator("#threads-pane");
export const threadPane = (page) => page.locator("#thread-pane");
export const messages = (page) => page.getByRole("group", { name: "Messages" });
export const message = (page, text) => messages(page).getByRole("article").filter({ hasText: text });

/** Waits until the page's event stream is open, so later changes are not missed. */
export async function expectLive(page) {
  await expect(page.getByRole("status").filter({ hasText: /^Live$/ })).toBeVisible();
}

export const EMAIL = "ada@example.com";

/** Opens a sign-in link and presses "Sign in". */
export async function openLink(page, link) {
  await page.goto(link);
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
}

/** Signs a person in with a fresh link to a board where they may use `team/`. */
export async function signIn(page, pageErrors, board) {
  const link = await board.signInLink(EMAIL);
  await board.grant("team/", EMAIL);
  // The page asks who it is signed in as before anyone has signed in.
  pageErrors.allow(401, "/v1/web/session");
  await openLink(page, link);
  await expectLive(page);
  return link;
}

/** Starts a thread through the form. */
export async function startThread(page, channel, text) {
  await page.getByRole("button", { name: "New thread" }).click();
  const form = page.getByRole("form", { name: "Start a thread" });
  await form.getByRole("textbox", { name: "Channel" }).fill(channel);
  await form.getByRole("textbox", { name: "Message" }).fill(text);
  await form.getByRole("button", { name: "Post thread" }).click();
  await expect(message(page, text)).toBeVisible();
}

/** Replies in the open thread through the reply box. */
export async function reply(page, text) {
  const form = page.getByRole("form", { name: "Reply in this thread" });
  await form.getByRole("textbox", { name: "Reply" }).fill(text);
  await form.getByRole("button", { name: "Reply" }).click();
  await expect(message(page, text)).toBeVisible();
}
