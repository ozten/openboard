// End-to-end tests: a real board, started from the workspace's built
// `openboard` binary, driven through the SDK. Build it first with
// `cargo build -p openboard-cli`, or set OPENBOARD_BIN.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { getEventListeners } from "node:events";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { createServer as createTcpServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { after, before, test } from "node:test";
import { fileURLToPath } from "node:url";

import { BoardError, Tasks, board, createTasksInChunks, seconds } from "../src/index.js";
import { boardFetch, parseFingerprint } from "../src/transport.js";

const BIN =
  process.env.OPENBOARD_BIN ?? fileURLToPath(new URL("../../../target/debug/openboard", import.meta.url));

let server;
let dir;
let url;

before(async () => {
  dir = mkdtempSync(join(tmpdir(), "openboard-sdk-"));
  server = spawn(BIN, ["--json", "serve", "--port", "0", "--data-dir", join(dir, "data")], {
    stdio: ["ignore", "pipe", "inherit"],
  });
  const first = await new Promise((resolve, reject) => {
    const lines = createInterface({ input: server.stdout });
    lines.once("line", resolve);
    server.once("error", reject);
    server.once("exit", (code) => reject(new Error(`serve exited with ${code}`)));
  });
  url = JSON.parse(first).url;
});

after(() => {
  server?.kill("SIGTERM");
  rmSync(dir, { recursive: true, force: true });
});

const as = (profile) => board({ url, profile, token: undefined, fingerprint: undefined });

test("an http:// url is accepted only for this machine", async () => {
  const fetch = async () => assert.fail("nothing is sent");
  for (const url of [
    "http://localhost:7878",
    "HTTP://LocalHost",
    "http://127.0.0.1:7878",
    "http://127.0.0.2",
    "http://127.255.255.254:1",
    "http://[::1]:7878",
    "http://[0:0:0:0:0:0:0:1]",
    " http://localhost:7878/ ",
    "https://board.example",
  ]) {
    assert.doesNotThrow(() => board({ url, fingerprint: undefined }), url);
    assert.doesNotThrow(() => board({ url, fetch }), url);
  }
  for (const url of [
    "http://192.168.1.20:7878",
    "http://10.0.0.1",
    "http://128.0.0.1",
    "http://0.0.0.0:7878",
    "http://[::]:7878",
    "http://[::ffff:127.0.0.1]:7878",
    "http://[fe80::1]",
    "http://board.example",
    "http://localhost.",
    "http://x.localhost",
    "http://localhost.evil.example",
    "http://127.0.0.1.evil.example",
    "http://127.0.0.1@evil.example",
    "http://localhost:7878@evil.example",
    "http://user:secret@evil.example",
    "http://evil.example\\@127.0.0.1",
    "http://[",
    "http://127.0.0.1:99999",
    "https://[",
  ]) {
    for (const options of [{ url }, { url, fetch }]) {
      assert.throws(
        () => board(options),
        (error) => error instanceof BoardError && error.code === "usage" && !error.message.includes("secret"),
        url,
      );
    }
  }
});

test("a redirect is not followed", async () => {
  const seen = [];
  const elsewhere = createServer((request, response) => {
    seen.push(request.url);
    response.end("{}");
  });
  const local = createServer((request, response) => {
    response.writeHead(307, { location: `http://127.0.0.1:${elsewhere.address().port}${request.url}` }).end();
  });
  try {
    for (const server of [elsewhere, local]) {
      await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
    }
    const handle = board({ url: `http://127.0.0.1:${local.address().port}`, token: undefined, fingerprint: undefined });
    await assert.rejects(handle.post("notes", "hi"), { code: "bad_response", status: 307 });
    assert.deepEqual(seen, []);
  } finally {
    local.close();
    elsewhere.close();
  }
});

test("a url given with spaces around it works", async () => {
  const handle = board({ url: `  ${url}/  `, token: undefined, fingerprint: undefined });
  assert.equal((await handle.me()).actor.handle, "local");
});

test("a local board is reached directly, whatever proxy the environment names", async () => {
  let connections = 0;
  const proxy = createTcpServer((socket) => {
    connections += 1;
    socket.destroy();
  });
  try {
    await new Promise((resolve) => proxy.listen(0, "127.0.0.1", resolve));
    const at = `http://127.0.0.1:${proxy.address().port}`;
    const script = `
      import { board } from ${JSON.stringify(new URL("../src/index.js", import.meta.url).href)};
      for (const url of process.argv.slice(1)) {
        await board({ url }).post("proxy", "hello");
      }
      process.exit(0);
    `;
    const urls = [url, url.replace("127.0.0.1", "localhost")];
    const child = spawn(process.execPath, ["--input-type=module", "-e", script, ...urls], {
      env: { PATH: process.env.PATH, NODE_USE_ENV_PROXY: "1", HTTP_PROXY: at, http_proxy: at },
      stdio: ["ignore", "ignore", "inherit"],
      timeout: 10_000,
      killSignal: "SIGKILL",
    });
    const code = await new Promise((resolve) => child.once("exit", resolve));
    assert.equal(connections, 0);
    assert.equal(code, 0);
  } finally {
    proxy.close();
  }
});

async function listening(server) {
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return server.address().port;
}

test("an upgrade answer rejects", { timeout: 5000 }, async () => {
  const server = createTcpServer((socket) => {
    socket.once("data", () => socket.end("HTTP/1.1 101 Switching Protocols\r\nupgrade: x\r\nconnection: upgrade\r\n\r\n"));
  });
  try {
    const port = await listening(server);
    await assert.rejects(boardFetch()(`http://127.0.0.1:${port}/`), /closed without an answer/);
  } finally {
    server.close();
  }
});

test("a failed request leaves no listener on the signal", async () => {
  const server = createTcpServer();
  const port = await listening(server);
  await new Promise((resolve) => server.close(resolve));
  const { signal } = new AbortController();
  for (let i = 0; i < 12; i += 1) {
    await assert.rejects(boardFetch()(`http://127.0.0.1:${port}/`, { signal }), { code: "ECONNREFUSED" });
  }
  assert.equal(getEventListeners(signal, "abort").length, 0);
});

test("an abort during the TLS handshake closes the connection", async () => {
  const abort = new AbortController();
  let accepted;
  let ended;
  const closed = new Promise((resolve) => (ended = resolve));
  const server = createTcpServer((socket) => {
    accepted = socket;
    socket.once("data", () => abort.abort());
    socket.on("error", () => {});
    socket.on("close", () => ended("closed"));
  });
  let timer;
  try {
    const port = await listening(server);
    await assert.rejects(boardFetch()(`https://127.0.0.1:${port}/`, { signal: abort.signal }), { name: "AbortError" });
    const late = new Promise((resolve) => (timer = setTimeout(resolve, 2000, "open")));
    assert.equal(await Promise.race([closed, late]), "closed");
  } finally {
    clearTimeout(timer);
    accepted?.destroy();
    server.close();
  }
});

test("posts, replies, labels and reads", async () => {
  const lead = as("lead");
  const root = await lead.post("notes", { text: "first", id: "k1" });
  assert.equal(root.channel, "notes");
  assert.ok(root.cursor);
  const again = await lead.post("notes", { text: "first", id: "k1" });
  assert.equal(again.id, root.id);
  assert.equal(again.duplicate, true);
  await as("helper").reply(root.id, "second");
  await lead.label(root.id, { set: { status: "open" }, if: { status: null } });
  await assert.rejects(lead.label(root.id, { set: { status: "x" }, if: { status: null } }), (error) => {
    assert.ok(error instanceof BoardError);
    assert.equal(error.code, "label_conflict");
    return true;
  });
  const thread = await lead.thread(root.id);
  assert.equal(thread.replies.length, 1);
  assert.equal(thread.root.labels.status, "open");
  const list = await lead.threads({ channel: "notes", label: { status: "open" } });
  assert.equal(list.threads.length, 1);
  assert.equal((await lead.me()).actor.handle, "local/lead");
});

test("a lead plans, workers claim and settle, the lead waits on task state", async () => {
  const lead = as("lead");
  const worker = as("worker-1");
  const [fix, review] = await lead.tasks.createMany(
    "build",
    [
      { key: "fix", text: "fix the parser", labels: { role: "worker" } },
      { key: "review", text: "review the fix", needs: [{ key: "fix" }] },
    ],
    { id: "plan-1" },
  );
  assert.equal(fix.task.state, "ready");
  assert.equal(review.task.state, "waiting");
  const listed = await lead.tasks.list({ channel: "build" });

  const waiting = lead.wait(
    { channel: "build", label: "board.task=completed|blocked|failed", after: listed.cursor },
    { timeout: "30s" },
  );
  const claim = await worker.tasks.claim({ channel: "build", label: { role: "worker" }, wait: 5 });
  assert.ok(claim);
  assert.equal(claim.task.id, fix.id);
  assert.equal(claim.trust.creator.handle, "local/lead");
  assert.deepEqual(claim.warnings, []);
  await claim.renew("1m");
  // Another profile cannot use the claim.
  await assert.rejects(as("worker-2").tasks.held(fix.id, claim).complete(), { code: "claim_not_held" });
  const done = await claim.complete("tests pass");
  assert.equal(done.task.state, "completed");
  const event = await waiting;
  assert.equal(event.type, "task.completed");
  assert.equal(event.message_id, fix.id);
  // Its dependent is ready now, and a late call on the ended claim changes nothing.
  assert.equal((await lead.tasks.get(review.id)).task.task.state, "ready");
  await assert.rejects(claim.release(), { code: "claim_lost" });

  // Nothing else is ready for this label.
  assert.equal(await worker.tasks.claim({ channel: "build", label: { role: "worker" } }), null);
});

test("creators block, unblock, assign and cancel; workers block their claim", async () => {
  const lead = as("lead");
  const { task } = await lead.tasks.create("ops", { text: "pick a database" });
  const claim = await as("worker-1").tasks.claim(task.id, { lease: 30 });
  assert.equal(claim.leaseSecs, 30);
  const blocked = await claim.block("Postgres or SQLite?", { kind: "needs_input" });
  assert.equal(blocked.task.block_kind, "needs_input");
  assert.equal((await lead.tasks.unblock(task.id)).task.state, "ready");
  // On a local board its one principal holds every permission, task.manage
  // included, so the creator-only rule is tested on network boards.
  assert.equal((await lead.tasks.assign(task.id, "worker-2")).task.assignee, "local/worker-2");
  await assert.rejects(as("worker-1").tasks.claim(task.id), { code: "task_assigned" });
  assert.equal((await lead.tasks.cancel(task.id, "not needed")).task.state, "canceled");

  const { task: mine, claim: held } = await lead.tasks.create("ops", { text: "do it now", claim: true });
  assert.equal(held.task.id, mine.id);
  assert.equal((await held.fail("could not")).task.state, "failed");
  assert.equal((await lead.tasks.reopen(mine.id)).task.state, "ready");
});

test("a claim carries the board's warnings", async () => {
  const warnings = [{ code: "no_manifest", message: "no manifest", next: "declare one" }];
  const task = { id: "msg_1" };
  const tasks = new Tasks({ request: async () => ({ task, epoch: 1, token: "t", warnings }) });
  assert.deepEqual((await tasks.claim("msg_1")).warnings, warnings);
});

test("a long plan is written in ordered batches, once per id", async () => {
  const lead = as("lead");
  const plan = Array.from({ length: 20 }, (_, n) => ({
    key: `t${19 - n}`,
    text: `step ${19 - n}`,
    needs: n < 19 ? [{ key: `t${18 - n}` }] : [],
  }));
  const created = await createTasksInChunks(lead, "plan", plan, { id: "big" });
  assert.equal(created.length, 20);
  assert.equal(created[19].task.state, "ready");
  assert.ok(created.slice(0, 19).every((t) => t.task.state === "waiting"));
  const again = await createTasksInChunks(lead, "plan", plan, { id: "big" });
  assert.deepEqual(again.map((t) => t.id), created.map((t) => t.id));
});

test("events stream from a cursor", async () => {
  const lead = as("lead");
  const first = await lead.post("stream", "one");
  const controller = new AbortController();
  const seen = [];
  const reading = (async () => {
    for await (const event of lead.events({ channel: "stream", after: first.cursor }, { signal: controller.signal })) {
      seen.push(event);
      if (seen.length === 2) {
        controller.abort();
      }
    }
  })();
  await lead.post("stream", "two");
  await lead.post("stream", "three");
  await reading;
  assert.deepEqual(seen.map((e) => e.type), ["message.posted", "message.posted"]);
});

test("presence lists the seats that have been seen", async () => {
  await as("scout").post("presence", "here");
  const roster = await as("scout").presence();
  assert.equal(roster.windows.live_secs, 120);
  const local = roster.principals.find((principal) => principal.handle === "local");
  assert.ok(local);
  assert.equal(local.state, "live");
  const scout = local.seats.find((seat) => seat.handle === "local/scout");
  assert.equal(scout?.state, "live");
  assert.deepEqual(scout?.listening, []);
});

test("a local board lists no agents and takes no manifest", async () => {
  await as("scout").post("agents", "here");
  assert.deepEqual(await as("scout").agents(), { agents: [] });
  const manifest = { name: "scout", version: "1", description: "Looks around.", skills: [] };
  await assert.rejects(() => as("scout").declare(manifest), { code: "invalid_request" });
});

test("tasks carry skills, and a local board checks nobody", async () => {
  const lead = as("lead");
  const made = await lead.tasks.create("skilled", { text: "fix", requires: ["coding"], prefers: ["coding/rust"] });
  assert.deepEqual(made.task.task.requires, ["coding:owner"]);
  assert.deepEqual(made.task.task.prefers, ["coding/rust"]);
  assert.deepEqual(made.warnings, []);
  const [batched] = await lead.tasks.createMany("skilled", [{ text: "doc", requires: ["docs:self"] }]);
  assert.deepEqual(batched.task.requires, ["docs:self"]);
  const listed = await lead.tasks.list({ channel: "skilled", requires: "coding" });
  assert.deepEqual(listed.tasks.map((t) => t.root.id), [made.task.id]);
  const claim = await as("worker-1").tasks.claim({ channel: "skilled", requires: "docs" });
  assert.equal(claim.task.id, batched.id);
  assert.deepEqual(await lead.skills(), { skills: [], wanted: [] });

  const older = board({
    url,
    fetch: async () => new Response('{"tasks":[],"cursor":"ev_1_1"}', { status: 200 }),
  });
  await assert.rejects(older.tasks.list({ requires: "coding" }), { code: "invalid_request" });
});

test("a task can be held until a time, and reopened to start later", async () => {
  const lead = as("lead");
  const { task } = await lead.tasks.create("later", { text: "check", notBefore: "1h", maxAttempts: 3 });
  assert.equal(task.task.state, "waiting");
  assert.deepEqual(task.task.waiting_for, ["time"]);
  assert.ok(Date.parse(task.task.not_before) > Date.now());
  assert.equal(task.task.max_attempts, 3);
  assert.equal(task.task.attempts, 0);
  await assert.rejects(as("worker-1").tasks.claim(task.id), { code: "task_waiting" });

  await assert.rejects(lead.tasks.defer(task.id, undefined), { code: "usage" });
  assert.equal((await lead.tasks.get(task.id)).task.task.state, "waiting");
  assert.equal((await lead.tasks.defer(task.id, null)).task.state, "ready");
  const deferred = await lead.tasks.defer(task.id, "2030-01-01T00:00:00+01:00");
  assert.equal(deferred.task.not_before, "2029-12-31T23:00:00.000Z");
  await assert.rejects(lead.tasks.defer(task.id, "soon"), { code: "invalid_request" });
  await lead.tasks.cancel(task.id, "done with it");

  const [batched] = await lead.tasks.createMany("later", [{ text: "batched", notBefore: "1h", maxAttempts: 2 }]);
  assert.equal(batched.task.state, "waiting");
  assert.equal(batched.task.max_attempts, 2);

  const { task: flaky, claim } = await lead.tasks.create("later", { text: "flaky", claim: true });
  await claim.fail("not yet");
  const reopened = await lead.tasks.reopen(flaky.id, { notBefore: "10m" });
  assert.equal(reopened.task.state, "waiting");
  assert.deepEqual(reopened.task.waiting_for, ["time"]);
});

test("an older board that refuses a time or has no defer says to upgrade", async () => {
  const answer = (status, code) => async () =>
    new Response(JSON.stringify({ error: { code, message: "no", next: "something else" } }), {
      status,
      headers: { "x-openboard-api-level": "15" },
    });
  const older = board({ url, fetch: answer(400, "invalid_request") });
  const missing = board({ url, fetch: answer(404, "not_found") });
  for (const call of [
    () => older.tasks.create("build", { text: "x", notBefore: "1h" }),
    () => older.tasks.createMany("build", [{ text: "x", maxAttempts: 1 }]),
    () => older.tasks.reopen("msg_1", { notBefore: "1h" }),
    () => missing.tasks.defer("msg_1", "1h"),
  ]) {
    await assert.rejects(call(), (error) => /API level 16, and the board is at 15/.test(error.hint));
  }
  await assert.rejects(older.tasks.create("build", "x"), { hint: "something else" });
});

test("a null time or limit is left out of the request", async () => {
  const bodies = [];
  const answer = JSON.stringify({ task: { id: "msg_1" }, cursor: "ev_1_1" });
  const older = board({
    url,
    fetch: async (_, init) => {
      bodies.push(JSON.parse(init.body));
      return new Response(answer, { status: 200, headers: { "x-openboard-api-level": "15" } });
    },
  });
  await older.tasks.create("build", { text: "x", notBefore: null, maxAttempts: null });
  await older.tasks.reopen("msg_1", null);
  await older.tasks.reopen("msg_1", { notBefore: null });
  assert.deepEqual(bodies, [{ channel: "build", text: "x" }, {}, {}]);
});

test("helpers", () => {
  assert.equal(seconds("10m"), 600);
  assert.equal(seconds(5), 5);
  assert.throws(() => seconds("soon"), { code: "invalid_duration" });
  assert.equal(parseFingerprint(`sha256:${"A".repeat(64)}`), "a".repeat(64));
  assert.equal(parseFingerprint("sha1:00"), null);
  assert.throws(() => board({ url: "https://board.example:7878", fingerprint: "" }), { code: "certificate_mismatch" });
});

test("a network board is reached over pinned TLS with a token", async () => {
  const netDir = mkdtempSync(join(tmpdir(), "openboard-sdk-net-"));
  const net = spawn(BIN, ["--json", "serve", "--network", "--open", "--port", "0", "--data-dir", join(netDir, "data")], {
    stdio: ["ignore", "pipe", "inherit"],
  });
  try {
    const started = JSON.parse(
      await new Promise((resolve, reject) => {
        createInterface({ input: net.stdout }).once("line", resolve);
        net.once("exit", (code) => reject(new Error(`serve exited with ${code}`)));
      }),
    );
    const run = (args, extraEnv = {}) =>
      new Promise((resolve, reject) => {
        const child = spawn(BIN, args, {
          env: { ...process.env, OPENBOARD_CONFIG_DIR: join(netDir, "config"), ...extraEnv },
          stdio: ["ignore", "pipe", "inherit"],
        });
        let out = "";
        child.stdout.on("data", (chunk) => (out += chunk));
        child.on("exit", (code) => (code === 0 ? resolve(out) : reject(new Error(`exit ${code}: ${out}`))));
      });
    const { invite } = JSON.parse(await run(["--json", "invite", "sdk-agent", "--data-dir", join(netDir, "data")]));
    await run(["--json", "join", invite]);
    const { readFileSync } = await import("node:fs");
    const login = JSON.parse(readFileSync(join(netDir, "config", "logins.json"), "utf8")).logins[0];

    const lead = board({ url: started.url, fingerprint: started.fingerprint, token: login.token, profile: "lead" });
    assert.equal((await lead.me()).actor.handle, "sdk-agent/lead");
    const { task } = await lead.tasks.create("build", "only the creator cancels");
    await assert.rejects(lead.as("worker").tasks.cancel(task.id, "no"), { code: "not_task_creator" });
    assert.equal((await lead.tasks.cancel(task.id, "yes")).task.state, "canceled");

    // Another certificate's pin is refused before anything is sent.
    const wrong = board({ url: started.url, fingerprint: `sha256:${"0".repeat(64)}`, token: login.token });
    await assert.rejects(wrong.me(), { code: "certificate_mismatch" });
    // No token: the board refuses.
    await assert.rejects(board({ url: started.url, fingerprint: started.fingerprint, token: "" }).me(), {
      code: "unauthenticated",
    });
  } finally {
    net.kill("SIGTERM");
    rmSync(netDir, { recursive: true, force: true });
  }
});
