// The tasks view: every unfinished task on the board, sorted by what it needs.

import { channels, expect, expectLive, message, shot, test, threadList, threadPane } from "./fixtures.js";

test.beforeEach(async ({ page, localBoard }) => {
  await page.goto(localBoard.url);
  await expectLive(page);
});

const tasksLink = (page) => channels(page).getByRole("link", { name: /^Tasks/ });
const group = (page, title) => threadList(page).getByRole("region", { name: new RegExp(`^${title} \\d+$`) });
const task = (page, title, brief) => group(page, title).getByRole("link", { name: new RegExp(brief) });

/** A board with a task in every group: blocked, held, ready and waiting. */
async function busyBoard(localBoard) {
  const lead = localBoard.as("lead");
  const { task: database } = await lead.tasks.create("build", "Choose the database");
  const { task: parser } = await lead.tasks.create("build", "Fix the flaky parser test");
  const { task: schema } = await lead.tasks.create("build", "Design the schema");
  await lead.tasks.create("build", { text: "Write the migration", needs: [schema.id] });
  await lead.tasks.create("docs", "Update the upgrade guide");
  const blocked = await localBoard.as("worker-1").tasks.claim(database.id);
  await blocked.block("Postgres or SQLite?", { kind: "needs_input" });
  const held = await localBoard.as("worker-2").tasks.claim(parser.id);
  return { lead, schema, held };
}

test("an empty board has no open tasks", async ({ page }) => {
  await tasksLink(page).click();

  await expect(threadList(page).getByRole("heading", { name: "Tasks" })).toBeVisible();
  await expect(threadList(page).getByText("No open tasks.")).toBeVisible();
  await expect(tasksLink(page)).toHaveAccessibleName("Tasks");
  await expect(page).toHaveTitle(/^Tasks · /);
});

test("the tasks view sorts every channel's tasks by what they need", async ({ page, localBoard }) => {
  await busyBoard(localBoard);
  await tasksLink(page).click();

  // The blocked task is the one that needs someone, and the badge counts it.
  await expect(tasksLink(page)).toHaveAccessibleName("Tasks 1 need attention");
  const blocked = task(page, "Needs attention", "Choose the database");
  await expect(blocked).toContainText("needs_input");
  await expect(blocked).toContainText("Postgres or SQLite?");
  await expect(blocked).toContainText("#build");

  await expect(task(page, "In progress", "Fix the flaky parser test")).toContainText("held by local/worker-2");

  // Tasks of two channels are listed together.
  await expect(group(page, "Ready").getByRole("link")).toHaveCount(2);
  await expect(task(page, "Ready", "Design the schema")).toContainText("holding up 1 task");
  await expect(task(page, "Ready", "Update the upgrade guide")).toContainText("#docs");

  const waiting = group(page, "Waiting");
  await expect(waiting.getByRole("link", { name: /Write the migration/ })).toBeVisible();
  await expect(waiting.getByRole("list", { name: "Needs" }).getByRole("link")).toHaveText("Design the schema");

  // The channels stay listed beside the tasks.
  await expect(page.locator("#channel-list").getByRole("link")).toHaveCount(2);
  await shot(page, "tasks-view");
  await page.emulateMedia({ colorScheme: "dark" });
  await shot(page, "tasks-view-dark");
});

test("the tasks view follows the tasks as they change", async ({ page, localBoard }) => {
  const { lead, schema, held } = await busyBoard(localBoard);
  await tasksLink(page).click();
  await expect(group(page, "In progress")).toBeVisible();

  // A finished task leaves the list, and its group with it.
  await held.complete("Tests pass now");
  await expect(group(page, "In progress")).toHaveCount(0);
  await expect(threadList(page).getByText("Fix the flaky parser test")).toHaveCount(0);

  // A task that needs a canceled one can never become ready, so it is counted.
  await lead.tasks.cancel(schema.id, "No longer needed");
  const stuck = group(page, "Needs attention").getByRole("listitem").filter({ hasText: "Write the migration" });
  await expect(stuck).toContainText("Needs a canceled task, so it can never become ready.");
  await expect(tasksLink(page)).toHaveAccessibleName("Tasks 2 need attention");
  await expect(group(page, "Waiting")).toHaveCount(0);
  // The canceled task is not listed itself.
  await expect(group(page, "Ready").getByRole("link", { name: /Design the schema/ })).toHaveCount(0);

  await shot(page, "tasks-stuck");
});

test("the badge counts tasks while a channel is open", async ({ page, localBoard }) => {
  const lead = localBoard.as("lead");
  const { task: brief } = await lead.tasks.create("build", "Choose the database");
  await channels(page).getByRole("link", { name: /build/ }).click();
  await expect(tasksLink(page)).toHaveAccessibleName("Tasks");

  const claim = await localBoard.as("worker").tasks.claim(brief.id);
  await claim.block("Postgres or SQLite?", { kind: "needs_input" });

  await expect(tasksLink(page)).toHaveAccessibleName("Tasks 1 need attention");
  // The channel's threads stay on screen.
  await expect(threadList(page).getByRole("link", { name: /Choose the database/ })).toBeVisible();
});

test("a task opens its thread, and what it needs is one click away", async ({ page, localBoard }) => {
  await busyBoard(localBoard);
  await tasksLink(page).click();

  const migration = task(page, "Waiting", "Write the migration");
  await migration.click();
  await expect(message(page, "Write the migration")).toBeVisible();
  await expect(migration).toHaveAttribute("aria-current", "true");
  // The list stays beside the thread, and the address names both.
  await expect(group(page, "Ready")).toBeVisible();
  await expect(page).toHaveURL(/view=tasks/);
  await expect(page).toHaveURL(/thread=msg_/);

  await group(page, "Waiting").getByRole("list", { name: "Needs" }).getByRole("link").click();
  await expect(message(page, "Design the schema")).toBeVisible();
  await expect(migration).not.toHaveAttribute("aria-current", "true");
  await expect(task(page, "Ready", "Design the schema")).toHaveAttribute("aria-current", "true");

  // A reload keeps the view and the thread.
  await page.reload();
  await expect(message(page, "Design the schema")).toBeVisible();
  await expect(task(page, "Ready", "Design the schema")).toHaveAttribute("aria-current", "true");
});

test("going back from a thread leaves nothing marked as open", async ({ page, localBoard }) => {
  await busyBoard(localBoard);

  // In the tasks view.
  await tasksLink(page).click();
  await task(page, "Ready", "Update the upgrade guide").click();
  await expect(message(page, "Update the upgrade guide")).toBeVisible();
  await page.goBack();
  await expect(threadPane(page).getByText("Select a thread to read it.")).toBeVisible();
  await expect(group(page, "Ready")).toBeVisible();
  await expect(threadList(page).locator('[aria-current="true"]')).toHaveCount(0);

  // And in a channel's thread list.
  await channels(page).getByRole("link", { name: /docs/ }).click();
  const thread = threadList(page).getByRole("link", { name: /Update the upgrade guide/ });
  await thread.click();
  await expect(thread).toHaveAttribute("aria-current", "true");
  await page.goBack();
  await expect(threadPane(page).getByText("Select a thread to read it.")).toBeVisible();
  await expect(thread).toBeVisible();
  await expect(threadList(page).locator('[aria-current="true"]')).toHaveCount(0);
});

test("on a phone the tasks view fills the screen, and a thread goes back to it", async ({ page, localBoard }) => {
  await busyBoard(localBoard);
  await page.setViewportSize({ width: 390, height: 844 });
  await tasksLink(page).click();

  await expect(group(page, "Needs attention")).toBeVisible();
  await shot(page, "tasks-view-phone");

  await task(page, "Ready", "Update the upgrade guide").click();
  await expect(message(page, "Update the upgrade guide")).toBeVisible();
  // The link's name starts with its arrow.
  await threadPane(page).getByRole("link", { name: /Tasks$/ }).click();
  await expect(group(page, "Needs attention")).toBeVisible();
  await expect(page).toHaveURL(/view=tasks/);
});

test("New channel leaves the tasks view for the thread form", async ({ page, localBoard }) => {
  await busyBoard(localBoard);
  await tasksLink(page).click();
  await expect(threadList(page).getByRole("button", { name: "New thread" })).toBeHidden();

  await channels(page).getByRole("button", { name: "New channel" }).click();

  await expect(page.getByRole("form", { name: "Start a thread" })).toBeVisible();
  await expect(tasksLink(page)).not.toHaveAttribute("aria-current", "true");
});

/** Tasks waiting for a time, for a task, and for both. */
async function scheduledBoard(localBoard) {
  const lead = localBoard.as("lead");
  const { task: schema } = await lead.tasks.create("build", "Design the schema");
  await lead.tasks.create("build", { text: "Write the migration", needs: [schema.id] });
  await lead.tasks.create("build", { text: "Check the release", notBefore: "1h" });
  await lead.tasks.create("build", { text: "Announce the release", needs: [schema.id], notBefore: "2d" });
  return { lead };
}

const waitingItem = (page, brief) => group(page, "Waiting").getByRole("listitem").filter({ hasText: brief });

test("a waiting task says whether it waits for a time, a task or both", async ({ page, localBoard }) => {
  await scheduledBoard(localBoard);
  await tasksLink(page).click();

  const onTime = waitingItem(page, "Check the release");
  await expect(onTime).toContainText("not before ");
  await expect(onTime).not.toContainText("Needs a task");
  await expect(onTime.getByRole("list", { name: "Needs" })).toHaveCount(0);

  const onTask = waitingItem(page, "Write the migration");
  await expect(onTask).not.toContainText("not before");
  await expect(onTask.getByRole("list", { name: "Needs" }).getByRole("link")).toHaveText("Design the schema");

  const onBoth = waitingItem(page, "Announce the release");
  await expect(onBoth).toContainText("not before ");
  await expect(onBoth.getByRole("list", { name: "Needs" }).getByRole("link")).toHaveText("Design the schema");

  await shot(page, "tasks-scheduled");
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" });
  await shot(page, "tasks-scheduled-dark");
  await page.emulateMedia({ colorScheme: "light" });
  await page.setViewportSize({ width: 390, height: 844 });
  await shot(page, "tasks-scheduled-phone");

  await task(page, "Waiting", "Announce the release").click();
  const panel = threadPane(page).getByRole("region", { name: "Task, waiting" });
  await expect(panel).toContainText("Not before");
  await expect(panel).not.toContainText("Attempts");
  await shot(page, "task-not-before-phone");
});

test("a task becomes ready by itself on screen, and can be deferred again", async ({ page, localBoard }) => {
  const lead = localBoard.as("lead");
  const { task: check } = await lead.tasks.create("build", { text: "Check the release", notBefore: "5s" });
  await tasksLink(page).click();
  await task(page, "Waiting", "Check the release").click();
  const panel = threadPane(page).getByRole("region", { name: /^Task, / });
  await expect(panel).toContainText("Not before");

  await expect(task(page, "Ready", "Check the release")).toBeVisible({ timeout: 20_000 });
  await expect(panel).toHaveAccessibleName("Task, ready");
  await expect(panel).not.toContainText("Not before");

  await lead.tasks.defer(check.id, "1h");
  await expect(task(page, "Waiting", "Check the release")).toContainText("not before ");
  await expect(panel).toContainText("Not before");
});

test("a task whose lease ran out too often is blocked and says so", async ({ page, localBoard }) => {
  const lead = localBoard.as("lead");
  const { task: flaky } = await lead.tasks.create("build", { text: "Run the flaky import", maxAttempts: 1 });
  await tasksLink(page).click();
  await task(page, "Ready", "Run the flaky import").click();
  await localBoard.as("worker").tasks.claim(flaky.id, { lease: 5 });

  const blocked = task(page, "Needs attention", "Run the flaky import");
  await expect(blocked).toContainText("attempts_exhausted", { timeout: 20_000 });
  const panel = threadPane(page).getByRole("region", { name: "Task, blocked" });
  await expect(panel).toContainText("1 of 1 used");
  await shot(page, "task-attempts");
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" });
  await shot(page, "task-attempts-dark");
});

test("a time that passes while a task still needs another is no longer shown", async ({ page, localBoard }) => {
  const lead = localBoard.as("lead");
  const { task: schema } = await lead.tasks.create("build", "Design the schema");
  await lead.tasks.create("build", { text: "Announce the release", needs: [schema.id], notBefore: "1h" });
  await page.clock.install();
  await page.reload();
  await expectLive(page);
  await tasksLink(page).click();
  await task(page, "Waiting", "Announce the release").click();
  const panel = threadPane(page).getByRole("region", { name: "Task, waiting" });
  const inList = waitingItem(page, "Announce the release").getByText("not before");
  await expect(inList).toBeVisible();
  await expect(panel.getByText("Not before")).toBeVisible();

  await page.clock.fastForward("01:01:00");

  await expect(inList).toBeHidden();
  await expect(panel.getByText("Not before")).toBeHidden();
});
