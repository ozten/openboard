// Fixtures for the browser tests: a real board for each test, started from
// the built `openboard` binary on a free port with its own data directory.
// Every test also fails on an uncaught page error or a console error, which
// is how a Content-Security-Policy violation shows up.

import { spawn } from "node:child_process";
import { generateKeyPairSync, sign } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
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
async function serve(extraArgs, body, port = 0) {
  const dir = mkdtempSync(join(tmpdir(), "openboard-browser-"));
  const data = join(dir, "data");
  const env = cleanEnv(join(dir, "config"));
  const server = spawn(BIN, ["--json", "serve", ...extraArgs, "--port", String(port), "--data-dir", data], {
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
 * lets someone read and post there (or what `verbs` says), and `agent(name)` enrolls an agent and
 * returns an SDK client for it. `paste(lines, ...args)` runs `openboard` in a
 * shell that `lines` were pasted into.
 */
async function networkBoard({ browser }, use) {
  await serve(["--network", "--bind", "127.0.0.1"], async ({ url, fingerprint, dir, data, env }) => {
    const invite = async (who) => JSON.parse(await run(["--json", "invite", who, "--data-dir", data], env));
    await use({
      url,
      signInLink: async (email) => (await invite(email)).link,
      grant: (pattern, who, verbs = "read,post,react,label,create", options = []) =>
        run(["admin", "grant", pattern, who, verbs, ...options, "--data-dir", data], env),
      ungrant: (id) => run(["admin", "ungrant", id, "--data-dir", data], env),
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

/** A port that was free a moment ago, for a board whose public URL has to name it. */
function freePort() {
  return new Promise((resolve, reject) => {
    const probe = createServer();
    probe.once("error", reject);
    probe.listen(0, "127.0.0.1", () => {
      const { port } = probe.address();
      probe.close(() => resolve(port));
    });
  });
}

const base64url = (data) => Buffer.from(data).toString("base64url");

/**
 * A network board that can offer sign-in providers. `addProvider(name, ...)`
 * adds one, and page routing stands in for its helper, which vouches for the
 * address last given to `signsInAs(email)`. `standIn(context)` routes another
 * browser context to it, and `managerInvites(...args)` sets who may invite.
 */
async function signInBoard({ browser, context }, use) {
  const port = await freePort();
  const url = `https://localhost:${port}`;
  const { privateKey, publicKey } = generateKeyPairSync("ec", { namedCurve: "P-384" });
  const { x, y } = publicKey.export({ format: "jwk" });
  const point = Buffer.concat([Buffer.from([4]), Buffer.from(x, "base64url"), Buffer.from(y, "base64url")]);
  const issuers = new Map();
  let email;

  const standIn = (into) => into.route("https://signin.example/**", (route) => {
    const request = new URL(route.request().url());
    const provider = request.pathname.split("/")[1];
    const now = Math.floor(Date.now() / 1000);
    const claims = {
      provider,
      iss: issuers.get(provider),
      subject: email,
      login: email,
      email,
      aud: url,
      nonce: request.searchParams.get("nonce"),
      iat: now,
      exp: now + 60,
    };
    const payload = base64url(JSON.stringify(claims));
    const signature = sign("sha384", Buffer.from(payload), { key: privateKey, dsaEncoding: "ieee-p1363" });
    return route.fulfill({
      status: 303,
      headers: { location: `${url}/join#assertion=${payload}.${base64url(signature)}` },
    });
  });
  await standIn(context);

  await serve(
    ["--network", "--bind", "127.0.0.1", "--public-url", url],
    async ({ dir, data, env }) => {
      const keyFile = join(dir, "signin.pub");
      writeFileSync(keyFile, `${base64url(point)}\n`);
      await use({
        url,
        addProvider: async (name, { issuer, label } = {}) => {
          issuers.set(name, issuer);
          const args = ["admin", "signin", "add", name, "--helper-url", `https://signin.example/${name}`];
          args.push("--public-key", keyFile, "--data-dir", data);
          if (issuer) {
            args.push("--issuer", issuer);
          }
          if (label) {
            args.push("--label", label);
          }
          await run(args, env);
        },
        signsInAs: (address) => (email = address),
        standIn,
        invite: (who) => run(["invite", who, "--data-dir", data], env),
        grant: (pattern, who, verbs = "read,post,react,label,create") =>
          run(["admin", "grant", pattern, who, verbs, "--data-dir", data], env),
        managerInvites: (...args) =>
          run(["admin", "people-policy", "--manager-invites", ...args, "--yes", "--data-dir", data], env),
      });
      await closePages(browser);
    },
    port,
  );
}

export const test = base.extend({
  localBoard,
  networkBoard,
  signInBoard,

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

export const tasksLink = (page) => channels(page).getByRole("link", { name: /^Tasks/ });
export const taskGroup = (page, title) =>
  threadList(page).getByRole("region", { name: new RegExp(`^${title} \\d+$`) });
export const task = (page, title, brief) => taskGroup(page, title).getByRole("link", { name: new RegExp(brief) });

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
