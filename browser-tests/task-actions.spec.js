// The buttons on a task in the thread pane: who gets which, and what they do.

import {
  EMAIL,
  expect,
  expectLive,
  message,
  openLink,
  shot,
  task,
  taskGroup,
  tasksLink,
  test,
  threadPane,
} from "./fixtures.js";

const panel = (page) => threadPane(page).getByRole("region", { name: /^Task, / });
const buttons = (page) => panel(page).getByRole("group", { name: "Task actions" }).getByRole("button");
const button = (page, name) => buttons(page).and(page.getByRole("button", { name, exact: true }));
const form = (page, name) => threadPane(page).getByRole("form", { name });
const submit = (within, name) => within.getByRole("button", { name, exact: true });
const HELD = "You hold this task. Keep this tab open: it renews the claim.";
const ENDED = "Your claim on this task ended.";
const CHANGED = "This task changed while the form was open. Its newer version is now shown above.";

const taskPath = (id, action) => `/v1/boards/general/tasks/${id}/${action}`;

/** Opens the board and then the thread of the task `id`. */
async function openTask(page, url, id) {
  await page.goto(`${url}/?view=tasks&thread=${id}`);
  await expectLive(page);
  await expect(panel(page)).toBeVisible();
}

/** A task made by `local/lead`, which the browser's `local` counts as its own. */
async function newTask(localBoard, brief, options = {}) {
  const lead = localBoard.as("lead");
  const { task: created } = await lead.tasks.create("build", { text: brief, ...options });
  return { lead, id: created.id };
}

async function blockedTask(localBoard, brief = "Choose the database") {
  const made = await newTask(localBoard, brief);
  const claim = await localBoard.as("worker").tasks.claim(made.id);
  await claim.block("Postgres or SQLite?", { kind: "needs_input" });
  return made;
}

async function claimOnPage(page) {
  await button(page, "Claim").click();
  await expect(panel(page)).toContainText(HELD);
}

test("unblocking with a reply posts it and returns the task to the queue", async ({ page, localBoard }) => {
  const { lead, id } = await blockedTask(localBoard);
  await openTask(page, localBoard.url, id);
  await expect(task(page, "Needs attention", "Choose the database")).toBeVisible();
  await expect(buttons(page)).toHaveText(["Unblock", "Cancel task"]);

  await button(page, "Unblock").click();
  const unblock = form(page, "Unblock this task");
  const reply = unblock.getByRole("textbox", { name: "Reply (optional)" });
  await expect(reply).toBeFocused();
  await expect(submit(unblock, "Unblock")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(unblock).toHaveCount(0);
  await expect(button(page, "Unblock")).toBeFocused();

  await button(page, "Unblock").click();
  await reply.fill("Use SQLite");
  await shot(page, "task-unblock-form");
  await submit(unblock, "Reply and unblock").click();

  await expect(message(page, "Use SQLite")).toBeVisible();
  await expect(panel(page)).toHaveAccessibleName("Task, ready");
  await expect(taskGroup(page, "Needs attention")).toHaveCount(0);
  const seen = await lead.tasks.get(id);
  expect(seen.task.task.state).toBe("ready");
  expect(seen.replies.map((each) => each.text)).toEqual(["Use SQLite"]);
});

test("a failed task is reopened", async ({ page, localBoard }) => {
  const { lead, id } = await newTask(localBoard, "Import the data");
  await (await localBoard.as("worker").tasks.claim(id)).fail("The file is missing");
  await openTask(page, localBoard.url, id);
  await expect(buttons(page)).toHaveText(["Reopen", "Cancel task"]);

  await button(page, "Reopen").click();
  await page.keyboard.press("Control+Enter");
  await expect(form(page, "Reopen this task")).toHaveCount(0);

  await button(page, "Claim").waitFor();
  await expect(panel(page)).toHaveAccessibleName("Task, ready");
  expect((await lead.tasks.get(id)).replies).toEqual([]);
});

test("canceling needs a reason and is final", async ({ page, localBoard }) => {
  const { lead, id } = await newTask(localBoard, "Write the release notes");
  await openTask(page, localBoard.url, id);
  await shot(page, "task-ready");

  await button(page, "Cancel task").click();
  const cancel = form(page, "Cancel this task");
  await expect(cancel).toContainText("Canceling is final");
  await submit(cancel, "Cancel task").click();
  await expect(cancel.getByRole("textbox", { name: "Reason" })).toBeFocused();
  await submit(cancel, "Keep task").click();
  await expect(cancel).toHaveCount(0);
  expect((await lead.tasks.get(id)).task.task.state).toBe("ready");

  await button(page, "Cancel task").click();
  await cancel.getByRole("textbox", { name: "Reason" }).fill("No release this week");
  await shot(page, "task-cancel-form");
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" });
  await shot(page, "task-cancel-form-dark");
  await submit(cancel, "Cancel task").click();

  await expect(panel(page)).toHaveAccessibleName("Task, canceled");
  await expect(panel(page)).toContainText("No release this week");
  await expect(buttons(page)).toHaveCount(0);
});

test("a claimed task is completed with a result, and what needed it is ready", async ({ page, localBoard }) => {
  const { lead, id } = await newTask(localBoard, "Design the schema");
  const { task: next } = await lead.tasks.create("build", { text: "Write the migration", needs: [id] });
  await openTask(page, localBoard.url, id);

  await claimOnPage(page);
  await expect(buttons(page)).toHaveText(["Complete", "Block", "Fail", "Release", "Cancel task"]);
  await expect(button(page, "Complete")).toBeFocused();
  await expect(taskGroup(page, "In progress")).toBeVisible();
  await shot(page, "task-held");
  await page.setViewportSize({ width: 390, height: 844 });
  await shot(page, "task-held-phone");

  await button(page, "Complete").click();
  const complete = form(page, "Complete this task");
  await complete.getByRole("textbox", { name: "Result (optional)" }).fill("Three tables");
  await submit(complete, "Complete").click();

  await expect(panel(page)).toHaveAccessibleName("Task, completed");
  await expect(panel(page)).toContainText("Three tables");
  await expect(panel(page)).not.toContainText(ENDED);
  await expect(buttons(page)).toHaveCount(0);
  expect((await lead.tasks.get(next.id)).task.task.state).toBe("ready");
});

test("a claim outlives a reload and can be released", async ({ page, localBoard }) => {
  const { lead, id } = await newTask(localBoard, "Fix the flaky test");
  await openTask(page, localBoard.url, id);
  await claimOnPage(page);

  await page.reload();
  await expect(panel(page)).toContainText(HELD);

  await button(page, "Release").click();
  await expect(panel(page)).toHaveAccessibleName("Task, ready");
  await expect(button(page, "Claim")).toBeFocused();
  await expect(panel(page)).not.toContainText(HELD);
  await expect(panel(page)).not.toContainText(ENDED);
  expect((await lead.tasks.get(id)).task.task.state).toBe("ready");
});

for (const [action, field, kind, state] of [
  ["Block", "What do you need?", "needs_input", "blocked"],
  ["Fail", "Reason", undefined, "failed"],
]) {
  test(`a claimed task can be ${state}`, async ({ page, localBoard }) => {
    const { lead, id } = await newTask(localBoard, "Deploy the service");
    await openTask(page, localBoard.url, id);
    await claimOnPage(page);

    await button(page, action).click();
    const open = form(page, `${action} this task`);
    await open.getByRole("textbox", { name: field }).fill("No credentials");
    await submit(open, action).click();

    await expect(panel(page)).toHaveAccessibleName(`Task, ${state}`);
    const after = (await lead.tasks.get(id)).task.task;
    expect([after.state, after.reason, after.block_kind]).toEqual([state, "No credentials", kind]);
  });
}

test("a claim canceled by someone else is said to have ended", async ({ page, pageErrors, localBoard }) => {
  const { lead, id } = await newTask(localBoard, "Index the archive");
  await openTask(page, localBoard.url, id);
  await claimOnPage(page);

  pageErrors.allow(409, taskPath(id, "renew"));
  await lead.tasks.cancel(id, "Not needed");

  await expect(panel(page)).toContainText(ENDED);
  await expect(panel(page)).toHaveAccessibleName("Task, canceled");
  await expect(buttons(page)).toHaveCount(0);
});

test("an edited brief ends the claim, until the next one", async ({ page, pageErrors, localBoard }) => {
  const { lead, id } = await newTask(localBoard, "Index the archive");
  await openTask(page, localBoard.url, id);
  await claimOnPage(page);

  pageErrors.allow(409, taskPath(id, "renew"));
  await lead.edit(id, "Index the whole archive");

  await expect(panel(page)).toContainText(ENDED);
  await expect(button(page, "Complete")).toHaveCount(0);
  await claimOnPage(page);
  await expect(panel(page)).not.toContainText(ENDED);
});

test("nothing is sent when the task changed under an open form", async ({ page, localBoard }) => {
  const { lead, id } = await blockedTask(localBoard);
  await openTask(page, localBoard.url, id);
  await button(page, "Unblock").click();
  const unblock = form(page, "Unblock this task");
  const reply = unblock.getByRole("textbox", { name: "Reply (optional)" });
  await reply.fill("Use SQLite");

  await lead.tasks.unblock(id);
  await (await localBoard.as("worker").tasks.claim(id)).block("Which SQLite version?");
  await submit(unblock, "Reply and unblock").click();

  await expect(unblock.getByRole("alert")).toContainText(CHANGED);
  await expect(panel(page)).toContainText("Which SQLite version?");
  await expect(reply).toHaveValue("Use SQLite");
  await expect(reply).toBeFocused();
  const untouched = await lead.tasks.get(id);
  expect(untouched.task.task.state).toBe("blocked");
  expect(untouched.replies).toEqual([]);

  await submit(unblock, "Reply and unblock").click();
  await expect(panel(page)).toHaveAccessibleName("Task, ready");
  await expect(message(page, "Use SQLite")).toBeVisible();
});

test("an edited brief is shown before a task is completed", async ({ page, pageErrors, localBoard }) => {
  const { lead, id } = await newTask(localBoard, "Count the users");
  await openTask(page, localBoard.url, id);
  await claimOnPage(page);
  await button(page, "Complete").click();
  const complete = form(page, "Complete this task");
  await complete.getByRole("textbox", { name: "Result (optional)" }).fill("Forty");

  pageErrors.allow(409, taskPath(id, "renew"));
  await lead.edit(id, "Count the active users");
  await submit(complete, "Complete").click();

  await expect(complete.getByRole("alert")).toContainText(CHANGED);
  await expect(message(page, "Count the active users")).toBeVisible();
  await submit(complete, "Complete").click();
  await expect(complete.getByRole("alert")).toContainText(ENDED);
  expect((await lead.tasks.get(id)).task.task.state).toBe("ready");
});

test("a retry after a failed unblock does not post the reply again", async ({ page, pageErrors, localBoard }) => {
  const { lead, id } = await blockedTask(localBoard);
  await openTask(page, localBoard.url, id);
  pageErrors.allow(500, taskPath(id, "unblock"));
  await page.route(
    `**${taskPath(id, "unblock")}`,
    (route) => route.fulfill({ status: 500, json: { error: { code: "internal", message: "Try again." } } }),
    { times: 1 },
  );
  await button(page, "Unblock").click();
  const unblock = form(page, "Unblock this task");
  await unblock.getByRole("textbox", { name: "Reply (optional)" }).fill("Use SQLite");
  await submit(unblock, "Reply and unblock").click();

  await expect(unblock.getByRole("alert")).toContainText("Your reply was posted, but the board did not confirm the change.");
  await submit(unblock, "Reply and unblock").click();

  await expect(panel(page)).toHaveAccessibleName("Task, ready");
  expect((await lead.tasks.get(id)).replies.map((each) => each.text)).toEqual(["Use SQLite"]);
});

test("a held claim is renewed without taking the focus", async ({ page, localBoard }) => {
  const { id } = await newTask(localBoard, "Watch the queue");
  await page.clock.install();
  await openTask(page, localBoard.url, id);
  let renewals = 0;
  page.on("request", (request) => {
    renewals += new URL(request.url()).pathname === taskPath(id, "renew") ? 1 : 0;
  });
  await claimOnPage(page);
  const until = panel(page).locator(".task-lease time");
  const before = await until.getAttribute("datetime");
  await button(page, "Release").focus();

  // The board counts its own time, so the new lease has to end later by it.
  await page.waitForTimeout(1100);
  await page.clock.fastForward("01:00");

  await expect.poll(() => renewals).toBeGreaterThan(0);
  await expect(until).not.toHaveAttribute("datetime", before);
  await expect(button(page, "Release")).toBeFocused();
});

test("a claim this tab does not have is said to be held elsewhere", async ({ page, localBoard }) => {
  const { id } = await newTask(localBoard, "Review the plan");
  await openTask(page, localBoard.url, id);
  await claimOnPage(page);

  await page.evaluate(() => sessionStorage.clear());
  await page.reload();

  await expect(panel(page)).toContainText("You claimed this task, but this tab does not have the claim.");
  await expect(buttons(page)).toHaveText(["Cancel task"]);
});

// ----- A network board ---------------------------------------------------

/** An agent's blocked task and ready task, and the person signed in holding `verbs`. */
async function teamBoard(page, pageErrors, networkBoard, verbs) {
  const link = await networkBoard.signInLink(EMAIL);
  await networkBoard.grant("team/", EMAIL, verbs);
  const agent = await networkBoard.agent("swarm");
  await networkBoard.grant("team/", "swarm", "read,post,create,task");
  const { task: database } = await agent.tasks.create("team/build", "Choose the database");
  await (await agent.tasks.claim(database.id)).block("Postgres or SQLite?");
  const { task: parser } = await agent.tasks.create("team/build", "Fix the parser");
  pageErrors.allow(401, "/v1/web/session");
  await openLink(page, link);
  await expectLive(page);
  return { agent, blocked: database.id, ready: parser.id };
}

/** Opens a task and waits for the page to have read the person's verbs. */
async function openWithVerbs(page, url, id) {
  const read = page.waitForResponse((response) => new URL(response.url()).pathname.endsWith("/explain"));
  await openTask(page, url, id);
  await read;
}

test("a person with no task verbs sees no buttons", async ({ page, pageErrors, networkBoard }) => {
  const { blocked, ready } = await teamBoard(page, pageErrors, networkBoard, "read,post");
  for (const id of [blocked, ready]) {
    await openWithVerbs(page, networkBoard.url, id);
    await expect(buttons(page)).toHaveCount(0);
  }
});

test("a task manager unblocks an agent's task", async ({ page, pageErrors, networkBoard }) => {
  const { agent, blocked } = await teamBoard(page, pageErrors, networkBoard, "read,post,task.manage");
  await openWithVerbs(page, networkBoard.url, blocked);

  await button(page, "Unblock").click();
  await submit(form(page, "Unblock this task"), "Unblock").click();

  await expect(panel(page)).toHaveAccessibleName("Task, ready");
  expect((await agent.tasks.get(blocked)).task.task.state).toBe("ready");
});

test("a worker may claim but not change someone else's task", async ({ page, pageErrors, networkBoard }) => {
  const { blocked, ready } = await teamBoard(page, pageErrors, networkBoard, "read,post,task.create,task.claim");
  await openWithVerbs(page, networkBoard.url, ready);
  await expect(buttons(page)).toHaveText(["Claim"]);

  await openWithVerbs(page, networkBoard.url, blocked);
  await expect(buttons(page)).toHaveCount(0);
});

/** An event from a write just made may have the page reading as its session ends. */
function allowLateReads(pageErrors, id) {
  for (const path of ["channels", "tasks", "presence", "explain", `threads/${id}`]) {
    pageErrors.allow(401, `/v1/boards/general/${path}`);
  }
}

test("signing out releases the claim", async ({ page, pageErrors, networkBoard }) => {
  const { agent, ready } = await teamBoard(page, pageErrors, networkBoard, "read,post,task.claim");
  await openWithVerbs(page, networkBoard.url, ready);
  await claimOnPage(page);

  allowLateReads(pageErrors, ready);
  await page.getByRole("button", { name: "Sign out" }).click();

  await expect(page.getByText("You signed out.")).toBeVisible();
  expect((await agent.tasks.get(ready)).task.task.state).toBe("ready");
  expect(await page.evaluate(() => sessionStorage.length)).toBe(0);
});

// ----- Timing ------------------------------------------------------------

/**
 * Holds the next request to `url` until `release`. With `served`, the board
 * has answered it already and only the answer is held back.
 */
async function hold(page, url, { served = false } = {}) {
  const gate = Promise.withResolvers();
  const reached = Promise.withResolvers();
  await page.route(
    url,
    async (route) => {
      const response = served ? await route.fetch() : null;
      reached.resolve();
      await gate.promise;
      await (response ? route.fulfill({ response }) : route.fallback());
    },
    { times: 1 },
  );
  return { reached: reached.promise, release: gate.resolve };
}

const holdThread = (page, id) => hold(page, `**/v1/boards/general/threads/${id}?*`);

const notDone = (page, action, brief) => page.getByText(`${action} was not done on the task “${brief}”.`);

const OTHER = "bo@example.com";

/** Signs this browser in as someone else, in another tab. */
async function signInAsOther(context, networkBoard, verbs, pattern = "team/") {
  const link = await networkBoard.signInLink(OTHER);
  await networkBoard.grant(pattern, OTHER, verbs);
  const tab = await context.newPage();
  await openLink(tab, link);
  await expectLive(tab);
}

async function openCancelForm(page, reason) {
  await button(page, "Cancel task").click();
  const cancel = form(page, "Cancel this task");
  await cancel.getByRole("textbox", { name: "Reason" }).fill(reason);
  return cancel;
}

test("a task form is not sent as whoever signed in meanwhile", async ({
  page,
  context,
  pageErrors,
  networkBoard,
}) => {
  const verbs = "read,post,task.manage";
  const { agent, blocked } = await teamBoard(page, pageErrors, networkBoard, verbs);
  await openWithVerbs(page, networkBoard.url, blocked);
  const cancel = await openCancelForm(page, "Not needed");
  const guard = await holdThread(page, blocked);
  await submit(cancel, "Cancel task").click();
  await guard.reached;

  await signInAsOther(context, networkBoard, verbs);
  // The first tab learns of it while the form is still being sent.
  const boards = await hold(page, `${networkBoard.url}/v1/boards`);
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await boards.reached;
  await expect(page.getByRole("banner")).toContainText(OTHER);
  await expect(cancel).toHaveCount(0);
  const read = page.waitForResponse((response) => new URL(response.url()).pathname.endsWith(`/threads/${blocked}`));
  guard.release();
  await read;
  await page.waitForTimeout(500);

  await expect(page.getByText(`This browser is now signed in as ${OTHER}`)).toBeVisible();
  await expect(notDone(page, "Cancel task", "Choose the database")).toHaveCount(0);
  expect((await agent.tasks.get(blocked)).task.task.state).toBe("blocked");
  boards.release();
});

test("a late failure does not show the brief to whoever signed in since", async ({
  page,
  context,
  pageErrors,
  networkBoard,
}) => {
  const verbs = "read,post,task.manage";
  const { agent } = await teamBoard(page, pageErrors, networkBoard, verbs);
  const { task: secret } = await agent.tasks.create("team/secret", "Rotate the root password");
  await openWithVerbs(page, networkBoard.url, secret.id);
  const cancel = await openCancelForm(page, "Not needed");
  const guard = await holdThread(page, secret.id);
  await submit(cancel, "Cancel task").click();
  await guard.reached;
  await tasksLink(page).click();
  await expect(panel(page)).toHaveCount(0);

  await signInAsOther(context, networkBoard, verbs, "team/build");
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  const signedInAs = page.getByText(`This browser is now signed in as ${OTHER}`);
  await expect(signedInAs).toBeVisible();

  pageErrors.allow(404, `/v1/boards/general/threads/${secret.id}`);
  const read = page.waitForResponse((response) => response.status() === 404);
  guard.release();
  await read;
  await page.waitForTimeout(500);

  await expect(page.getByText("Rotate the root password")).toHaveCount(0);
  await expect(signedInAs).toBeVisible();
});

test("neither of two refused writes is sent again as someone else", async ({
  page,
  context,
  pageErrors,
  networkBoard,
}) => {
  const verbs = "read,post,react";
  const { agent, blocked } = await teamBoard(page, pageErrors, networkBoard, verbs);
  await openTask(page, networkBoard.url, blocked);
  const attempts = { messages: 0, reactions: 0 };
  const refusals = {};
  for (const [kind, url] of [
    ["messages", "**/v1/boards/general/messages"],
    ["reactions", "**/reactions/*"],
  ]) {
    const refuse = Promise.withResolvers();
    refusals[kind] = refuse.resolve;
    await page.route(url, async (route) => {
      attempts[kind] += 1;
      if (attempts[kind] > 1) {
        return route.fallback();
      }
      await refuse.promise;
      const error = { code: "csrf_failed", message: "Stale token." };
      return route.fulfill({ status: 403, json: { error } });
    });
  }
  await page.getByRole("textbox", { name: "Reply" }).fill("Only as me");
  await page.getByRole("button", { name: "Reply", exact: true }).click();
  await message(page, "Choose the database").getByRole("button", { name: "React" }).click();
  await page.getByRole("button", { name: "React with thumbsup" }).click();
  await expect.poll(() => [attempts.messages, attempts.reactions]).toEqual([1, 1]);

  await signInAsOther(context, networkBoard, verbs);
  pageErrors.allow(403, `/v1/boards/general/messages/${blocked}/reactions/thumbsup`);
  pageErrors.allow(403, "/v1/boards/general/messages");
  refusals.reactions();
  await expect(page.getByRole("banner")).toContainText(OTHER);
  const rechecked = page.waitForResponse((response) => response.url().endsWith("/v1/web/session"));
  refusals.messages();
  await rechecked;
  await page.waitForTimeout(500);

  expect(attempts).toEqual({ messages: 1, reactions: 1 });
  expect((await agent.tasks.get(blocked)).replies).toEqual([]);
});

test("a change while the reply posts stops the unblock", async ({ page, localBoard }) => {
  const { lead, id } = await blockedTask(localBoard);
  await openTask(page, localBoard.url, id);
  let posts = 0;
  page.on("request", (request) => {
    posts += request.method() === "POST" && new URL(request.url()).pathname === "/v1/boards/general/messages" ? 1 : 0;
  });
  await button(page, "Unblock").click();
  const unblock = form(page, "Unblock this task");
  await unblock.getByRole("textbox", { name: "Reply (optional)" }).fill("Use SQLite");
  const posted = await hold(page, "**/v1/boards/general/messages", { served: true });
  await submit(unblock, "Reply and unblock").click();
  await posted.reached;
  await lead.tasks.unblock(id);
  await (await localBoard.as("worker").tasks.claim(id)).block("Which SQLite version?");
  posted.release();

  await expect(unblock.getByRole("alert")).toContainText(
    "Your reply was posted, but the task changed before anything else was done.",
  );
  await expect(panel(page)).toContainText("Which SQLite version?");
  expect((await lead.tasks.get(id)).task.task.state).toBe("blocked");

  await submit(unblock, "Reply and unblock").click();
  await expect(panel(page)).toHaveAccessibleName("Task, ready");
  expect(posts).toBe(1);
  expect((await lead.tasks.get(id)).replies.map((each) => each.text)).toEqual(["Use SQLite"]);
});

test("a reply sent again after leaving the thread is posted once", async ({ page, localBoard }) => {
  const { lead, id } = await blockedTask(localBoard);
  await lead.tasks.create("build", "Tag the release");
  await openTask(page, localBoard.url, id);
  const send = async () => {
    await button(page, "Unblock").click();
    const unblock = form(page, "Unblock this task");
    await unblock.getByRole("textbox", { name: "Reply (optional)" }).fill("Use SQLite");
    await submit(unblock, "Reply and unblock").click();
  };
  const first = await hold(page, "**/v1/boards/general/messages");
  await send();
  await first.reached;

  await task(page, "Ready", "Tag the release").click();
  await expect(message(page, "Tag the release")).toBeVisible();
  await task(page, "Needs attention", "Choose the database").click();
  await send();
  await expect(panel(page)).toHaveAccessibleName("Task, ready");

  first.release();
  await expect(notDone(page, "Unblock", "Choose the database")).toBeVisible();
  expect((await lead.tasks.get(id)).replies.map((each) => each.text)).toEqual(["Use SQLite"]);
});

for (const changes of [false, true]) {
  const name = changes ? "says so if the task changed" : "is still carried out";
  test(`a form sent just before leaving the thread ${name}`, async ({ page, localBoard }) => {
    const { lead, id } = await newTask(localBoard, "Prune the branches");
    await lead.tasks.create("build", "Tag the release");
    await openTask(page, localBoard.url, id);
    const cancel = await openCancelForm(page, "Not needed");
    const guard = await holdThread(page, id);
    await submit(cancel, "Cancel task").click();
    await guard.reached;

    await task(page, "Ready", "Tag the release").click();
    await expect(message(page, "Tag the release")).toBeVisible();
    if (changes) {
      await lead.tasks.block(id, "Wait for the review");
    }
    guard.release();

    const state = async () => (await lead.tasks.get(id)).task.task.state;
    if (changes) {
      await expect(notDone(page, "Cancel task", "Prune the branches")).toBeVisible();
      expect(await state()).toBe("blocked");
    } else {
      await expect.poll(state).toBe("canceled");
    }
  });
}

test("nothing can close a form or press a button while it is sent", async ({ page, localBoard }) => {
  const { id } = await newTask(localBoard, "Rotate the keys");
  await openTask(page, localBoard.url, id);
  const cancel = await openCancelForm(page, "Not needed");
  const guard = await holdThread(page, id);
  await submit(cancel, "Cancel task").click();
  await guard.reached;

  await expect(submit(cancel, "Keep task")).toBeDisabled();
  await expect(button(page, "Claim")).toBeDisabled();
  await expect(button(page, "Cancel task")).toBeDisabled();
  const card = message(page, "Rotate the keys");
  await expect(card.getByRole("button", { name: "React", exact: true })).toBeDisabled();
  await expect(card.getByRole("button", { name: "Label", exact: true })).toBeDisabled();
  await cancel.getByRole("textbox", { name: "Reason" }).press("Escape");
  await expect(cancel).toBeVisible();
  guard.release();
  await expect(panel(page)).toHaveAccessibleName("Task, canceled");
});

test("signing out waits for a task being completed", async ({ page, pageErrors, networkBoard }) => {
  const { agent, ready } = await teamBoard(page, pageErrors, networkBoard, "read,post,task.claim");
  await openWithVerbs(page, networkBoard.url, ready);
  await claimOnPage(page);
  await button(page, "Complete").click();
  const complete = form(page, "Complete this task");
  await complete.getByRole("textbox", { name: "Result (optional)" }).fill("Done");
  const guard = await holdThread(page, ready);
  await submit(complete, "Complete").click();
  await guard.reached;

  allowLateReads(pageErrors, ready);
  await page.getByRole("button", { name: "Sign out" }).click();
  await page.waitForTimeout(500);
  guard.release();

  await expect(page.getByText("You signed out.")).toBeVisible();
  const { task: after } = (await agent.tasks.get(ready)).task;
  expect([after.state, after.result]).toEqual(["completed", "Done"]);
});

test("signing out releases a claim still being made", async ({ page, pageErrors, networkBoard }) => {
  const { agent, ready } = await teamBoard(page, pageErrors, networkBoard, "read,post,task.claim");
  await openWithVerbs(page, networkBoard.url, ready);
  const claim = await hold(page, `**${taskPath(ready, "claim")}`, { served: true });
  await button(page, "Claim").click();
  await claim.reached;

  allowLateReads(pageErrors, ready);
  await page.getByRole("button", { name: "Sign out" }).click();
  await page.waitForTimeout(500);
  claim.release();

  await expect(page.getByText("You signed out.")).toBeVisible();
  const { task: after } = (await agent.tasks.get(ready)).task;
  expect([after.state, after.epoch]).toEqual(["ready", 1]);
  expect(await page.evaluate(() => sessionStorage.length)).toBe(0);
});

test("buttons follow verbs granted while the thread is open", async ({ page, pageErrors, networkBoard }) => {
  const { agent, blocked } = await teamBoard(page, pageErrors, networkBoard, "read,post");
  await openWithVerbs(page, networkBoard.url, blocked);
  await expect(buttons(page)).toHaveCount(0);

  await networkBoard.grant("team/build", EMAIL, "read,post,task.manage");
  await agent.tasks.unblock(blocked);
  await expect(buttons(page)).toHaveText(["Cancel task"]);

  await networkBoard.grant("team/build", EMAIL, "read,post,task.manage,task.claim");
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await expect(buttons(page)).toHaveText(["Claim", "Cancel task"]);
});

test("focus stays on the card when someone else takes its button away", async ({
  page,
  pageErrors,
  localBoard,
}) => {
  const { lead, id } = await newTask(localBoard, "Archive the logs");
  await openTask(page, localBoard.url, id);
  await claimOnPage(page);
  await button(page, "Complete").focus();

  pageErrors.allow(409, taskPath(id, "renew"));
  await lead.tasks.cancel(id, "Not needed");

  await expect(panel(page)).toContainText(ENDED);
  await expect(message(page, "Archive the logs")).toBeFocused();
  await expect(page.locator("#thread-announce")).toHaveText(ENDED);
});

test("canceling a task you hold does not say the claim ended", async ({ page, localBoard }) => {
  const { id } = await newTask(localBoard, "Migrate the wiki");
  await openTask(page, localBoard.url, id);
  await claimOnPage(page);
  const cancel = await openCancelForm(page, "Not needed");
  await submit(cancel, "Cancel task").click();

  await expect(panel(page)).toHaveAccessibleName("Task, canceled");
  await expect(panel(page)).not.toContainText(ENDED);
  expect(await page.evaluate(() => sessionStorage.length)).toBe(0);
});
