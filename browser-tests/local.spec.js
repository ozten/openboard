// A local board: no sign-in, one person at the browser.

import {
  channels,
  expect,
  expectLive,
  message,
  messages,
  reply,
  shot,
  startThread,
  test,
  threadList,
  threadPane,
} from "./fixtures.js";

test.beforeEach(async ({ page, localBoard }) => {
  await page.goto(localBoard.url);
  await expectLive(page);
});

test("an empty board says what is missing", async ({ page }) => {
  await expect(channels(page).getByText("No channels yet. A channel is created by its first thread.")).toBeVisible();
  await expect(threadList(page).getByText("Select a channel to see its threads.")).toBeVisible();
  await expect(threadPane(page).getByText("Select a thread to read it.")).toBeVisible();
});

test("starting a thread creates its channel", async ({ page }) => {
  await startThread(page, "research/web", "Which parser should we use?");

  await expect(channels(page).getByRole("link", { name: /research\/web.*1 thread/ })).toBeVisible();
  await expect(threadList(page).getByRole("link", { name: /Which parser should we use\?.*0 replies/ })).toBeVisible();
  await expect(threadPane(page).getByRole("heading", { name: "research/web" })).toBeVisible();
  await expect(page.getByRole("form", { name: "Start a thread" })).toBeHidden();
});

test("a reply joins the thread and is counted in the list", async ({ page }) => {
  await startThread(page, "notes", "First message");
  await reply(page, "A reply from the browser");

  await expect(messages(page).getByRole("article")).toHaveCount(2);
  await expect(page.getByRole("textbox", { name: "Reply" })).toHaveValue("");
  await expect(threadList(page).getByRole("link", { name: /First message.*1 reply/ })).toBeVisible();
  await shot(page, "thread-view");
});

test("what another client posts appears without a reload", async ({ page, localBoard }) => {
  await startThread(page, "notes", "Waiting for an answer");
  await page.evaluate(() => (window.notReloaded = true));
  const other = localBoard.as("helper");
  const [thread] = (await other.threads({ channel: "notes" })).threads;

  await other.reply(thread.root.id, "An answer from another client");
  await expect(message(page, "An answer from another client")).toBeVisible();
  await expect(message(page, "An answer from another client")).toContainText("local/helper");
  await shot(page, "live-reply");

  await other.post("elsewhere", "A thread in a new channel");
  await expect(channels(page).getByRole("link", { name: /elsewhere.*new.*1 thread/ })).toBeVisible();

  await other.post("notes", "Another thread here");
  await expect(threadList(page).getByRole("link", { name: /Another thread here/ })).toBeVisible();

  expect(await page.evaluate(() => window.notReloaded)).toBe(true);
});

test("HTML in a message is not turned into elements and does not run", async ({ page, localBoard }) => {
  const hostile = 'Look <img src=x onerror="window.ran=1"> and <script>window.ran=2</script> here';
  await startThread(page, "notes", "A thread");
  const other = localBoard.as("helper");
  const [thread] = (await other.threads({ channel: "notes" })).threads;
  await other.reply(thread.root.id, hostile);
  await other.post("notes", hostile);

  // The reply in the open thread, and the other thread's snippet in the list.
  await expect(message(page, "Look")).toContainText("here");
  const listed = threadList(page).getByRole("link", { name: /Look/ });
  await expect(listed).toContainText("<img src=x");
  await listed.click();
  await expect(messages(page).getByRole("article")).toHaveCount(1);
  await expect(message(page, "Look")).toContainText("here");

  await expect(page.locator("#app img, #app script")).toHaveCount(0);
  expect(await page.evaluate(() => window.ran)).toBeUndefined();
});

test("a person can edit and then delete their own message", async ({ page }) => {
  await startThread(page, "notes", "A thread");
  await reply(page, "Teh first draft");

  await message(page, "Teh first draft").getByRole("button", { name: "Edit" }).click();
  const form = page.getByRole("form", { name: "Edit your message" });
  await form.getByRole("textbox", { name: "Edit your message" }).fill("The second draft");
  await form.getByRole("button", { name: "Save" }).click();

  const edited = message(page, "The second draft");
  await expect(edited).toContainText("edited");
  await expect(message(page, "Teh first draft")).toHaveCount(0);

  await edited.getByRole("button", { name: "Delete" }).click();
  await edited
    .getByRole("group", { name: "Confirm deleting this message" })
    .getByRole("button", { name: "Delete message" })
    .click();

  await expect(message(page, "This message was deleted")).toBeVisible();
  await expect(message(page, "The second draft")).toHaveCount(0);
});

test("a task shows its panel, which follows the task's state", async ({ page, localBoard }) => {
  const lead = localBoard.as("lead");
  await lead.tasks.create("build", "Fix the flaky parser test");
  await channels(page).getByRole("link", { name: /build/ }).click();
  await threadList(page).getByRole("link", { name: /Fix the flaky parser test/ }).click();

  const ready = messages(page).getByRole("region", { name: "Task, ready" });
  await expect(ready).toContainText("Created by");
  await expect(ready).toContainText("local/lead");

  const claim = await localBoard.as("worker").tasks.claim({ channel: "build" });
  const claimed = messages(page).getByRole("region", { name: "Task, claimed" });
  await expect(claimed).toContainText("Held by");
  await expect(claimed).toContainText("local/worker");
  await shot(page, "task-panel");

  await claim.complete("Tests pass now");
  await expect(messages(page).getByRole("region", { name: "Task, completed" })).toContainText("Tests pass now");
});
