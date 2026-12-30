// The secret the `openboard` command keeps for a renewed token, read before
// each request. Against a stub transport; the command's own tests cover the
// renewing.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, test } from "node:test";

import { board } from "../src/index.js";
import { configDir, keptPath } from "../src/renewed.js";

let dir;
let before;

beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "openboard-sdk-renewed-"));
  before = process.env.OPENBOARD_CONFIG_DIR;
  process.env.OPENBOARD_CONFIG_DIR = dir;
});

afterEach(() => {
  if (before === undefined) {
    delete process.env.OPENBOARD_CONFIG_DIR;
  } else {
    process.env.OPENBOARD_CONFIG_DIR = before;
  }
  rmSync(dir, { recursive: true, force: true });
});

function keep(token, text) {
  const name = createHash("sha256").update(token).digest("hex").slice(0, 32);
  mkdirSync(join(dir, "renewed"), { recursive: true, mode: 0o700 });
  const file = join(dir, "renewed", `${name}.json`);
  writeFileSync(file, text ?? JSON.stringify({ version: 1, token: `${token}_next`, expires_at: "x" }), { mode: 0o600 });
  chmodSync(file, 0o600);
  return file;
}

/** A board that accepts the secrets in `accepted`, and records what it was sent. */
function stub(accepted, onRefuse = () => {}) {
  const sent = [];
  const fetch = async (_url, init) => {
    const secret = init.headers.authorization.replace("Bearer ", "");
    sent.push(secret);
    if (accepted.includes(secret)) {
      return new Response(JSON.stringify({ channels: [] }), { status: 200 });
    }
    onRefuse();
    return new Response(JSON.stringify({ error: { code: "unauthenticated", message: "no" } }), { status: 401 });
  };
  return { sent, handle: board({ url: "https://board.test", token: "obt_first", fetch }) };
}

test("the file is named as the command names it", () => {
  // The command's own tests expect the same name for this token.
  assert.equal(keptPath("obt_example"), join(dir, "renewed", "d4dcc9d24c52fe3f21b2caab68bb3e17"));
});

test("the configuration directory is found as the command finds it", () => {
  const env = { OPENBOARD_CONFIG_DIR: "/x", XDG_CONFIG_HOME: "/xdg", HOME: "/home/a", APPDATA: "/appdata" };
  assert.equal(configDir(env, "linux"), "/x");
  assert.equal(configDir({ ...env, OPENBOARD_CONFIG_DIR: "" }, "linux"), join("/xdg", "openboard"));
  for (const xdg of ["", "relative"]) {
    assert.equal(configDir({ XDG_CONFIG_HOME: xdg, HOME: "/home/a" }, "linux"), join("/home/a", ".config", "openboard"));
  }
  assert.equal(configDir({ APPDATA: "/appdata", HOME: "/home/a" }, "win32"), join("/appdata", "openboard"));
  assert.equal(configDir({}, "linux"), null);
});

test("the token is sent as given until it has been renewed, then the kept secret", async () => {
  const { sent, handle } = stub(["obt_first", "obt_first_next"]);
  await handle.channels();
  keep("obt_first");
  await handle.channels();
  assert.deepEqual(sent, ["obt_first", "obt_first_next"]);
});

test("a refused request is sent once more when the kept secret has changed", async () => {
  const { sent, handle } = stub(["obt_first_next"], () => keep("obt_first"));
  await handle.post("notes", "hello").catch((error) => assert.fail(error));
  assert.deepEqual(sent, ["obt_first", "obt_first_next"]);
});

test("a renewal that is still being written is waited for", async () => {
  const { sent, handle } = stub(["obt_first_next"], () => {
    const file = keep("obt_first");
    rmSync(file);
    writeFileSync(file.replace(/json$/, "lock"), "");
    // Longer than a second: a renewal may take a while to be answered.
    setTimeout(() => keep("obt_first"), 1500);
  });
  await handle.channels();
  assert.deepEqual(sent, ["obt_first", "obt_first_next"]);
});

test("a refusal is final when the secret has not changed, or again after one retry", async () => {
  const unchanged = stub([]);
  await assert.rejects(unchanged.handle.channels(), { code: "unauthenticated" });
  assert.deepEqual(unchanged.sent, ["obt_first"]);
  const twice = stub([], () => keep("obt_first"));
  await assert.rejects(twice.handle.channels(), { code: "unauthenticated" });
  assert.deepEqual(twice.sent, ["obt_first", "obt_first_next"]);
});

test("a kept file that cannot be used stops the request: the older secret is not sent", async () => {
  const { sent, handle } = stub(["obt_first"]);
  for (const bad of ["", "obt_leaked", '{"version":2,"token":"obt_leaked"}', '{"version":1}']) {
    keep("obt_first", bad);
    await assert.rejects(handle.channels(), (error) => {
      assert.equal(error.code, "login_file");
      assert.ok(!error.message.includes("leaked"), error.message);
      return true;
    });
  }
  if (process.platform !== "win32") {
    chmodSync(keep("obt_first"), 0o644);
    await assert.rejects(handle.channels(), { code: "insecure_login_file" });
  }
  assert.deepEqual(sent, []);
});

test("a configuration directory that cannot exist holds no secret", async () => {
  writeFileSync(join(dir, "a-file"), "");
  process.env.OPENBOARD_CONFIG_DIR = join(dir, "a-file");
  const { sent, handle } = stub(["obt_first"]);
  await handle.channels();
  assert.deepEqual(sent, ["obt_first"]);
});

// Root may search any directory, so there is nothing to test as root.
const canDeny = process.platform !== "win32" && process.getuid() !== 0;

test("a configuration directory this user may not search holds no secret, an unreadable file fails", { skip: !canDeny }, async () => {
  const { sent, handle } = stub(["obt_first"]);
  const file = keep("obt_first");
  chmodSync(file, 0o000);
  await assert.rejects(handle.channels(), { code: "login_file" });
  chmodSync(dir, 0o000);
  try {
    await handle.channels();
  } finally {
    chmodSync(dir, 0o700);
  }
  assert.deepEqual(sent, ["obt_first"]);
});
