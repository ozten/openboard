import { channels, expect, expectLive, openLink, shot, test, threadList } from "./fixtures.js";

const ADA = "ada@example.com";
const GRACE = "grace@example.com";
const PREVIEW = "/v1/boards/general/grants/preview";

const pane = (page) => threadList(page);
const group = (page, title) => pane(page).getByRole("region", { name: title, exact: true });
const row = (page, title, who) => group(page, title).getByRole("listitem").filter({ hasText: who });
const form = (page) => pane(page).getByRole("form", { name: /^(Give|Change) access$/ });
const who = (page) => form(page).getByRole("combobox", { name: "Who" });
const channel = (page) => form(page).getByRole("combobox", { name: "Channel" });
const can = (page) => form(page).getByRole("combobox", { name: "Can" });
const until = (page) => form(page).getByRole("combobox", { name: "Until" });
const save = (page) => form(page).getByRole("button", { name: "Save", exact: true });
const confirmation = (page) => pane(page).getByRole("group", { name: "Confirm", exact: true });
const removal = (page) => pane(page).getByRole("group", { name: "Confirm removal" });
const saved = (page) => pane(page).getByRole("status").filter({ hasText: /^Access saved\.$/ });
const boardName = (scope) => scope.getByRole("textbox", { name: /^Type the board's name, general, to confirm$/ });
const changedMeanwhile = (page) => pane(page).getByText("That grant changed meanwhile.");

const setHidden = (page, hidden) =>
  page.evaluate((value) => {
    Object.defineProperty(document, "hidden", { value, configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  }, hidden);

async function openAccess(page, pageErrors, board, grants) {
  const link = await board.signInLink(ADA);
  const ids = [];
  for (const [pattern, grantee, verbs] of grants) {
    ids.push(JSON.parse(await board.grant(pattern, grantee, verbs, ["--json"])).id);
  }
  pageErrors.allow(401, "/v1/web/session");
  await openLink(page, link);
  await expectLive(page);
  await channels(page).getByRole("link", { name: "Access", exact: true }).click();
  await expect(pane(page).getByRole("button", { name: "Give access" })).toBeVisible();
  return ids;
}

async function give(page, name, path, preset) {
  await pane(page).getByRole("button", { name: "Give access" }).click();
  await who(page).fill(name);
  if (path === "*") {
    await form(page).getByRole("radio", { name: "Whole board" }).check();
  } else {
    await channel(page).fill(path);
  }
  await can(page).selectOption(preset);
}

async function dark(page, name) {
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" });
  await shot(page, name);
  await page.emulateMedia({ colorScheme: "light" });
}

test("access is given, changed and removed, each with its effect shown first", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await networkBoard.signInLink(GRACE);
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["*", GRACE, "read,post"],
  ]);

  await give(page, GRACE, "build", "Read only");
  await expect(form(page)).toContainText(
    `In build and everything under it, ${GRACE} can now: read, post. After this change: read.`,
  );
  await expect(save(page)).toBeEnabled();
  await save(page).scrollIntoViewIfNeeded();
  await shot(page, "change-access-form");
  await dark(page, "change-access-form-dark");
  await save(page).click();

  await expect(saved(page)).toBeVisible();
  await expect(form(page)).toBeHidden();
  const added = row(page, "build and everything under it", GRACE);
  await expect(added).toContainText("Read only");

  await added.getByRole("button", { name: `Change access for ${GRACE}, build and everything under it` }).click();
  await expect(form(page)).toContainText(`Who: ${GRACE}`);
  await expect(form(page)).toContainText("Where: build and everything under it");
  await expect(can(page)).toHaveValue("Read only");
  await expect(until(page)).toHaveValue("keep");
  await expect(form(page)).toContainText(`This changes nothing for ${GRACE} there.`);
  await can(page).selectOption("Custom");
  await expect(form(page).getByRole("checkbox", { name: "read", exact: true })).toBeChecked();
  await form(page).getByRole("checkbox", { name: "react" }).check();
  await until(page).selectOption("7");
  await expect(form(page)).toContainText("After this change: read, react.");
  await expect(form(page)).toContainText("The grant will end 7 days after you save.");
  await save(page).click();

  await expect(saved(page)).toBeVisible();
  await expect(added).toContainText("read, react");
  await expect(added).toContainText("Until ");

  const remove = added.getByRole("button", { name: `Remove access for ${GRACE}, build and everything under it` });
  await remove.click();
  await expect(removal(page)).toContainText(`${GRACE} can now: read, react. After this change: read, post.`);
  await expect(removal(page).getByRole("button", { name: "Remove", exact: true })).toBeInViewport();
  await shot(page, "change-access-remove");
  await removal(page).getByRole("button", { name: "Cancel" }).click();
  await expect(removal(page)).toHaveCount(0);
  await expect(remove).toBeFocused();
  await remove.click();
  await removal(page).getByRole("button", { name: "Remove", exact: true }).click();

  await expect(saved(page)).toBeVisible();
  await expect(group(page, "build and everything under it")).toHaveCount(0);
});

test("a grant that is already there is changed, not added twice", async ({ page, pageErrors, networkBoard }) => {
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["build/", "agents", "read"],
  ]);

  await give(page, "All agents", "build/", "Take part");
  await until(page).selectOption("30");
  await expect(form(page)).toContainText("All agents already has a grant there.");
  await expect(save(page)).toBeDisabled();
  await form(page).getByRole("button", { name: "Change that grant" }).click();

  await expect(form(page)).toContainText("Who: All agents");
  await expect(can(page)).toHaveValue("Take part");
  await expect(until(page)).toHaveValue("30");
  await expect(form(page)).toContainText("agents with no grant of their own that reaches there can now: read.");
  await save(page).click();
  await expect(saved(page)).toBeVisible();
  await expect(group(page, "build and everything under it").getByRole("listitem")).toHaveCount(1);
});

test("everyone can only be given no access, and a name with a slash is refused", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);

  await give(page, "reviewer/nightly", "build", "Read only");
  await expect(form(page).getByRole("alert")).toHaveText("Type the agent's name without the profile, reviewer.");
  await expect(save(page)).toBeDisabled();

  await who(page).fill("Everyone");
  await expect(can(page)).toHaveValue("No access");
  await expect(can(page).locator("option[value='Read only']")).toBeDisabled();
  await expect(until(page).locator("option[value='7']")).toBeDisabled();
  await expect(form(page)).toContainText("services with no grant of their own");
  await expect(form(page)).toContainText(`In build and everything under it, ${ADA} can now: every permission.`);
  await save(page).click();
  await expect(confirmation(page)).toContainText("You will no longer be able to read there.");
  await confirmation(page).getByRole("button", { name: "Yes, save" }).click();
  await expect(row(page, "build and everything under it", "Everyone")).toContainText("No access");
});

test("a manager of one area is refused beyond what they hold", async ({ page, pageErrors, networkBoard }) => {
  await networkBoard.signInLink(GRACE);
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "read"],
    ["build/", ADA, "read,post,grant.manage"],
  ]);

  pageErrors.allow(403, PREVIEW);
  await give(page, GRACE, "build/api", "Manage");
  await expect(form(page).getByRole("alert")).toContainText("you do not hold");
  await expect(form(page).getByRole("alert")).toContainText("at build/api");
  await expect(save(page)).toBeDisabled();

  await can(page).selectOption("Read only");
  await expect(form(page).getByRole("alert")).toHaveCount(0);
  await expect(save(page)).toBeEnabled();
});

test("removing one's own right to manage takes a second confirmation", async ({ page, pageErrors, networkBoard }) => {
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["*", "people", "read"],
  ]);

  await row(page, "Whole board", ADA).getByRole("button", { name: /^Change access/ }).click();
  await can(page).selectOption("Read only");
  await save(page).click();
  await expect(confirmation(page)).toContainText("You will no longer be able to manage access there.");
  await expect(confirmation(page)).toContainText("Nobody will manage the whole board.");
  await expect(confirmation(page)).toContainText(
    "Only the operator can restore a manager, with openboard admin grant on the server.",
  );
  await expect(boardName(confirmation(page))).toBeFocused();
  await expect(confirmation(page)).not.toContainText("Someone else who manages");
  await confirmation(page).getByRole("button", { name: "Back" }).click();
  await expect(confirmation(page)).toBeHidden();
  await form(page).getByRole("button", { name: "Cancel" }).click();

  await row(page, "Whole board", ADA).getByRole("button", { name: /^Remove access/ }).click();
  await removal(page).getByRole("button", { name: "Remove", exact: true }).click();
  await expect(removal(page)).toContainText("Nobody will manage the whole board.");
  const yes = removal(page).getByRole("button", { name: "Yes, remove" });
  await expect(yes).toBeInViewport();
  await expect(yes).toBeDisabled();
  await expect(boardName(removal(page))).toBeFocused();
  for (const wrong of ["General", "gener"]) {
    await boardName(removal(page)).fill(wrong);
    await expect(yes).toBeDisabled();
    await boardName(removal(page)).press("Enter");
  }
  await expect(removal(page)).toBeVisible();
  await boardName(removal(page)).fill(" general ");
  await expect(yes).toBeEnabled();
  await shot(page, "change-access-lockout");
  await boardName(removal(page)).press("Enter");

  await expect(saved(page)).toBeVisible();
  await expect(pane(page).getByText("You do not manage access on this board.")).toBeVisible();
  await expect(channels(page).getByRole("link", { name: "Access", exact: true })).toBeHidden();
});

test("giving oneself a channel says that a notice will be posted", async ({ page, pageErrors, networkBoard }) => {
  const bot = await networkBoard.agent("bot");
  await networkBoard.grant("*", "bot");
  await bot.post("hr/pay", "Payroll");
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["hr/", "everyone", "none"],
  ]);

  await give(page, ADA, "hr", "Read only");
  await save(page).click();
  await expect(confirmation(page)).toContainText("A notice naming you will be posted in the channels you open.");
  await confirmation(page).getByRole("button", { name: "Yes, save" }).click();

  await expect(saved(page)).toBeVisible();
  await expect(channels(page).getByRole("link", { name: /hr\/pay/ })).toBeVisible();
});

test("a grant changed by the operator meanwhile is not overwritten", async ({ page, pageErrors, networkBoard }) => {
  const [, first, second] = await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["docs/", "agents", "read"],
    ["ops/", "agents", "read"],
  ]);

  await row(page, "docs and everything under it", "All agents").getByRole("button", { name: /^Change/ }).click();
  await can(page).selectOption("Take part");
  await expect(save(page)).toBeEnabled();
  await networkBoard.ungrant(first);
  pageErrors.allow(404, `/v1/boards/general/grants/${first}`);
  await save(page).click();
  await expect(changedMeanwhile(page)).toBeVisible();
  await expect(form(page)).toBeHidden();
  await expect(group(page, "docs and everything under it")).toHaveCount(0);

  await row(page, "ops and everything under it", "All agents").getByRole("button", { name: /^Remove/ }).click();
  await expect(removal(page).getByRole("button", { name: "Remove", exact: true })).toBeEnabled();
  await networkBoard.ungrant(second);
  pageErrors.allow(404, `/v1/boards/general/grants/${second}`);
  await removal(page).getByRole("button", { name: "Remove", exact: true }).click();
  await expect(changedMeanwhile(page)).toBeVisible();
  await expect(group(page, "ops and everything under it")).toHaveCount(0);
});

test("the minute refresh keeps an open form, and says when its grant is gone", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await page.clock.install();
  const [, id] = await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["docs/", "agents", "read"],
  ]);
  await row(page, "docs and everything under it", "All agents").getByRole("button", { name: /^Change/ }).click();
  await can(page).selectOption("Take part");
  await page.clock.runFor(500);
  await expect(save(page)).toBeEnabled();
  await can(page).focus();

  await networkBoard.grant("ops/", "agents", "read");
  await page.clock.fastForward(61_000);
  await expect(group(page, "ops and everything under it")).toBeVisible();
  await page.clock.runFor(500);
  await expect(can(page)).toHaveValue("Take part");
  await expect(can(page)).toBeFocused();

  await networkBoard.ungrant(id);
  await page.clock.fastForward(61_000);
  await expect(form(page)).toContainText("This grant changed or was removed meanwhile.");
  await expect(save(page)).toBeDisabled();
});

test("a save the board does not confirm is not sent again", async ({ page, pageErrors, networkBoard }) => {
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  let sent = 0;
  await page.route("**/v1/boards/general/grants", async (route) => {
    if (route.request().method() !== "POST") {
      return route.fallback();
    }
    sent += 1;
    await route.fetch();
    await route.fulfill({ status: 503, json: { error: { code: "unavailable", message: "The board is busy." } } });
  });

  await give(page, "All agents", "docs", "Read only");
  pageErrors.allow(503, "/v1/boards/general/grants");
  await save(page).click();

  await expect(form(page).getByRole("alert")).toContainText("Check the list before you try again.");
  await expect(form(page)).toContainText("All agents already has a grant there.");
  await expect(group(page, "docs and everything under it").getByRole("listitem")).toHaveCount(1);
  await expect(save(page)).toBeDisabled();
  expect(sent).toBe(1);
});

test("an end date shows what follows when the grant ends", async ({ page, pageErrors, networkBoard }) => {
  await networkBoard.signInLink(GRACE);
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["*", GRACE, "read,post"],
  ]);

  await give(page, GRACE, "build", "Read only");
  await until(page).selectOption("7");
  await expect(form(page)).toContainText("When it ends:");
  await expect(form(page)).toContainText(`In build and everything under it, ${GRACE} goes from read to read, post.`);
  await save(page).scrollIntoViewIfNeeded();
  await shot(page, "change-access-ending");
});

test("saving waits while the effect is worked out again", async ({ page, pageErrors, networkBoard }) => {
  await page.clock.install();
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  await give(page, "All agents", "docs", "Read only");
  await page.clock.runFor(500);
  await expect(save(page)).toBeEnabled();
  await save(page).focus();

  let release;
  const held = new Promise((resolve) => (release = resolve));
  await page.route("**/grants/preview", async (route) => {
    await held;
    await route.continue();
  });
  await networkBoard.grant("ops/", "agents", "read");
  await page.clock.fastForward(61_000);
  await expect(group(page, "ops and everything under it")).toBeVisible();
  await expect(save(page)).toBeDisabled();
  await page.clock.runFor(500);
  release();

  await expect(save(page)).toBeEnabled();
  await expect(save(page)).toBeFocused();
});

test("a removal whose effect cannot be read again is not confirmed", async ({ page, pageErrors, networkBoard }) => {
  await page.clock.install();
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  await row(page, "Whole board", ADA).getByRole("button", { name: /^Remove access/ }).click();
  await removal(page).getByRole("button", { name: "Remove", exact: true }).click();
  await boardName(removal(page)).fill("general");
  await expect(removal(page).getByRole("button", { name: "Yes, remove" })).toBeEnabled();

  await page.route("**/grants/preview", (route) =>
    route.fulfill({ status: 503, json: { error: { code: "unavailable", message: "The board is busy." } } }),
  );
  pageErrors.allow(503, PREVIEW);
  await networkBoard.grant("ops/", "agents", "read");
  await page.clock.fastForward(61_000);

  await expect(removal(page).getByRole("alert")).toContainText("The board is busy.");
  await expect(removal(page).getByRole("button", { name: "Remove", exact: true })).toBeDisabled();
});

test("one's own removal is not read as someone else's change", async ({ page, pageErrors, networkBoard }) => {
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["docs/", "agents", "read"],
  ]);
  await page.route("**/v1/boards/general/grants/grt_*", async (route) => {
    const answer = await route.fetch();
    await setHidden(page, true);
    const listed = page.waitForResponse((response) => response.url().endsWith("/grants"));
    await setHidden(page, false);
    await listed;
    await route.fulfill({ response: answer });
  });
  await row(page, "docs and everything under it", "All agents").getByRole("button", { name: /^Remove/ }).click();
  await removal(page).getByRole("button", { name: "Remove", exact: true }).click();

  await expect(saved(page)).toBeVisible();
  await expect(changedMeanwhile(page)).toHaveCount(0);
});

test("a grant's actions sit on its line on a wide screen", async ({ page, pageErrors, networkBoard }) => {
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  const grant = row(page, "Whole board", ADA);
  const top = async (locator) => (await locator.boundingBox()).y;
  const remove = grant.getByRole("button", { name: /^Remove access/ });
  const name = grant.getByText(ADA, { exact: true });
  expect(Math.abs((await top(remove)) - (await top(name)))).toBeLessThan(20);
  const lines = await name.evaluate((element) => {
    const text = document.createRange();
    text.selectNodeContents(element);
    return text.getClientRects().length;
  });
  expect(lines).toBe(1);

  await page.setViewportSize({ width: 390, height: 844 });
  expect(await top(remove)).toBeGreaterThan((await top(name)) + 40);
});

test("an unconfirmed removal's message goes once the effect is read again", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await page.clock.install();
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["docs/", "agents", "read"],
  ]);
  await page.route("**/v1/boards/general/grants/grt_*", (route) => {
    pageErrors.allow(503, new URL(route.request().url()).pathname);
    return route.fulfill({ status: 503, json: { error: { code: "unavailable", message: "The board is busy." } } });
  });
  await row(page, "docs and everything under it", "All agents").getByRole("button", { name: /^Remove/ }).click();
  await removal(page).getByRole("button", { name: "Remove", exact: true }).click();
  await expect(removal(page).getByRole("alert")).toContainText("Check the list before you try again.");
  await expect(removal(page).getByRole("button", { name: "Remove", exact: true })).toBeEnabled();

  await networkBoard.grant("ops/", "agents", "read");
  await page.clock.fastForward(61_000);

  await expect(group(page, "ops and everything under it")).toBeVisible();
  await expect(removal(page).getByRole("alert")).toHaveCount(0);
});

test("an area manager is told that others are affected, without names", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await networkBoard.signInLink(GRACE);
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "read,post"],
    ["*", GRACE, "read,post"],
    ["build/", ADA, "read,post,grant.manage"],
  ]);

  await give(page, "All people", "build", "Read only");

  await expect(form(page)).toContainText("Others with grants of their own are affected too.");
  await expect(form(page)).not.toContainText(GRACE);
});

test("leaving the view closes the form", async ({ page, pageErrors, networkBoard }) => {
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  await give(page, "All agents", "docs", "Read only");
  await channels(page).getByRole("link", { name: "Tasks" }).click();
  await channels(page).getByRole("link", { name: "Access", exact: true }).click();
  await expect(form(page)).toBeHidden();
  await pane(page).getByRole("button", { name: "Give access" }).click();
  await expect(who(page)).toHaveValue("");
});

test("on a phone the form and its effect fit the screen", async ({ page, pageErrors, networkBoard }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await networkBoard.signInLink(GRACE);
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["*", GRACE, "read,post"],
  ]);

  await give(page, GRACE, "build", "Read only");
  await expect(save(page)).toBeEnabled();
  await save(page).scrollIntoViewIfNeeded();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  await shot(page, "change-access-form-phone");
  await can(page).selectOption("Custom");
  await expect(save(page)).toBeEnabled();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  await save(page).click();
  await expect(saved(page)).toBeVisible();
});

test("names and channels are shown as text", async ({ page, pageErrors, networkBoard }) => {
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  const markup = "<img src=x onerror=alert(1)>";

  pageErrors.allow(400, PREVIEW);
  await give(page, markup, "build", "Read only");
  await expect(form(page).getByRole("alert")).toContainText("not an agent's name");
  await expect(save(page)).toBeDisabled();
  await who(page).fill("All agents");
  pageErrors.allow(400, PREVIEW);
  await channel(page).fill(markup);
  await expect(form(page).getByRole("alert")).toContainText("invalid pattern");
  await expect(pane(page).locator("img")).toHaveCount(0);
});

test("a difference that starts later is shown with its date", async ({ page, pageErrors, networkBoard }) => {
  await networkBoard.signInLink(GRACE);
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  await networkBoard.grant("*", GRACE, "read", ["--expires", "1d"]);

  await give(page, GRACE, "build", "Read only");

  await expect(form(page)).toContainText(`${GRACE} can now: read. No difference for ${GRACE} there until `);
  await expect(form(page)).toContainText(
    new RegExp(`From .+: in build and everything under it, ${GRACE} can: read\\. Without this change: nothing\\.`),
  );
  await expect(form(page)).not.toContainText("This changes nothing");
  await expect(form(page).getByText("No difference for")).toHaveCount(1);
  await save(page).scrollIntoViewIfNeeded();
  await shot(page, "change-access-later");
});

test("a removal that fails after the list changed reads its effect again", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["docs/", "agents", "read"],
  ]);
  let release;
  const held = new Promise((resolve) => (release = resolve));
  await page.route("**/v1/boards/general/grants/grt_*", async (route) => {
    pageErrors.allow(409, new URL(route.request().url()).pathname);
    await held;
    await route.fulfill({ status: 409, json: { error: { code: "conflict", message: "Not now." } } });
  });
  await row(page, "docs and everything under it", "All agents").getByRole("button", { name: /^Remove/ }).click();
  await expect(removal(page)).toContainText("After this change: nothing.");
  await removal(page).getByRole("button", { name: "Remove", exact: true }).click();

  await networkBoard.grant("*", "agents", "post");
  await setHidden(page, true);
  await setHidden(page, false);
  await expect(group(page, "Whole board")).toContainText("All agents");
  release();

  await expect(removal(page)).toContainText("After this change: post.");
  await expect(removal(page).getByRole("alert")).toContainText("Not now.");
  await expect(removal(page).getByRole("button", { name: "Remove", exact: true })).toBeEnabled();
});

test("five later moments are shown, and that more follow", async ({ page, pageErrors, networkBoard }) => {
  await networkBoard.signInLink(GRACE);
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  for (const [days, verbs] of ["post", "react", "label", "create", "delete", "task"].entries()) {
    await networkBoard.grant("*", GRACE, `read,${verbs}`, ["--expires", `${days + 1}d`]);
  }

  await give(page, GRACE, "build", "Read only");

  const lines = form(page).locator("p").filter({ hasText: /^From / });
  await expect(lines).toHaveCount(5);
  await expect(form(page)).toContainText(`More changes follow for ${GRACE} after that.`);
  await save(page).scrollIntoViewIfNeeded();
  await shot(page, "change-access-turns");
});

test("an end date for the last manager asks for the board's name", async ({ page, pageErrors, networkBoard }) => {
  await page.clock.install();
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  await row(page, "Whole board", ADA).getByRole("button", { name: /^Change access/ }).click();
  await until(page).selectOption("7");
  await page.clock.runFor(500);
  await save(page).click();

  await expect(confirmation(page)).toContainText(/From .+, nobody will manage the whole board\./);
  await expect(boardName(confirmation(page))).toHaveAccessibleDescription(/nobody will manage the whole board/);
  const yes = confirmation(page).getByRole("button", { name: "Yes, save" });
  await expect(yes).toBeDisabled();
  await boardName(confirmation(page)).fill("generally");
  await boardName(confirmation(page)).press("Enter");
  await boardName(confirmation(page)).press("Control+Enter");
  await expect(yes).toBeDisabled();
  await expect(boardName(confirmation(page))).toHaveValue("generally");

  let release;
  const held = new Promise((resolve) => (release = resolve));
  await page.route("**/grants/preview", async (route) => {
    await held;
    await route.continue();
  });
  await boardName(confirmation(page)).fill("general");
  await expect(yes).toBeEnabled();
  await setHidden(page, true);
  await networkBoard.grant("ops/", "agents", "read");
  await setHidden(page, false);
  await expect(group(page, "ops and everything under it")).toBeVisible();
  await expect(yes).toBeDisabled();
  await boardName(confirmation(page)).fill("general");
  await expect(yes).toBeDisabled();
  await page.clock.runFor(500);
  release();
  await expect(yes).toBeEnabled();
  await expect(boardName(confirmation(page))).toHaveValue("general");

  await boardName(confirmation(page)).scrollIntoViewIfNeeded();
  await yes.scrollIntoViewIfNeeded();
  await shot(page, "change-access-lockout-end");
  await yes.click();
  await expect(saved(page)).toBeVisible();
});

test("a removal's typed name is cleared when its effect changes", async ({ page, pageErrors, networkBoard }) => {
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["*", "people", "read"],
  ]);
  await row(page, "Whole board", ADA).getByRole("button", { name: /^Remove access/ }).click();
  await removal(page).getByRole("button", { name: "Remove", exact: true }).click();
  await expect(boardName(removal(page))).toHaveAccessibleDescription(/nobody will manage the whole board/i);
  await boardName(removal(page)).fill("general");

  await setHidden(page, true);
  await networkBoard.grant("*", "people", "post");
  await setHidden(page, false);

  await expect(removal(page)).toContainText("After this change: read, post.");
  await expect(boardName(removal(page))).toHaveValue("");
  await expect(removal(page).getByRole("button", { name: "Yes, remove" })).toBeDisabled();
});

test("a date that moves with the clock is updated under the typed name", async ({ page, pageErrors, networkBoard }) => {
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  let later = 0;
  await page.route("**/grants/preview", async (route) => {
    const response = await route.fetch();
    const json = await response.json();
    json.unmanaged_from = new Date(Date.parse(json.unmanaged_from) + later).toISOString();
    await route.fulfill({ response, json });
  });
  await row(page, "Whole board", ADA).getByRole("button", { name: /^Change access/ }).click();
  await until(page).selectOption("7");
  await page.clock.runFor(500);
  await save(page).click();
  const warning = confirmation(page).getByText(/nobody will manage/);
  const first = await warning.textContent();
  await boardName(confirmation(page)).fill("gener");

  later = 86_400_000;
  await setHidden(page, true);
  await networkBoard.grant("ops/", "agents", "read");
  await setHidden(page, false);
  await expect(group(page, "ops and everything under it")).toBeVisible();
  await page.clock.runFor(500);

  await expect(warning).not.toHaveText(first);
  await expect(boardName(confirmation(page))).toHaveValue("gener");
  await expect(boardName(confirmation(page))).toBeFocused();
});

test("the caret stays put in the name field when the list is read again", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  await row(page, "Whole board", ADA).getByRole("button", { name: /^Remove access/ }).click();
  await removal(page).getByRole("button", { name: "Remove", exact: true }).click();
  const field = boardName(removal(page));
  await field.fill("genral");
  await field.evaluate((input) => input.setSelectionRange(3, 3));

  await setHidden(page, true);
  await networkBoard.grant("ops/", "agents", "read");
  await setHidden(page, false);
  await expect(group(page, "ops and everything under it")).toBeVisible();
  await expect(field).toBeFocused();
  await field.press("e");
  await expect(field).toHaveValue("general");
});

for (const action of ["removal", "change"]) {
  test(`a ${action} that would now leave nobody managing asks for the board's name`, async ({
    page,
    pageErrors,
    networkBoard,
  }) => {
    await networkBoard.signInLink(GRACE);
    const [mine, other] = await openAccess(page, pageErrors, networkBoard, [
      ["*", ADA, "all"],
      ["*", GRACE, "all"],
      ["*", "people", "read"],
    ]);
    const own = row(page, "Whole board", ADA);
    let confirm;
    let asked;
    if (action === "removal") {
      await own.getByRole("button", { name: /^Remove access/ }).click();
      await removal(page).getByRole("button", { name: "Remove", exact: true }).click();
      confirm = removal(page).getByRole("button", { name: "Yes, remove" });
      asked = removal(page);
    } else {
      await own.getByRole("button", { name: /^Change access/ }).click();
      await can(page).selectOption("Read only");
      await page.clock.runFor(500);
      await save(page).click();
      confirm = confirmation(page).getByRole("button", { name: "Yes, save" });
      asked = confirmation(page);
    }
    await expect(confirm).toBeEnabled();
    await expect(boardName(asked)).toHaveCount(0);

    await networkBoard.ungrant(other);
    pageErrors.allow(409, `/v1/boards/general/grants/${mine}`);
    await confirm.click();
    await expect(row(page, "Whole board", GRACE)).toHaveCount(0);
    await page.clock.runFor(500);

    await expect(asked).toContainText("Access changed while you were confirming.");
    await expect(asked).toContainText("Nobody will manage the whole board.");
    await expect(confirm).toBeDisabled();
    await expect(own).toContainText("Manage");
    await boardName(asked).fill("general");
    await confirm.click();
    await expect(saved(page)).toBeVisible();
  });
}

for (const action of ["removed", "read only"]) {
  test(`a name typed for a later date does not cover one's grant being ${action} at once`, async ({
    page,
    pageErrors,
    networkBoard,
  }) => {
    await networkBoard.signInLink(GRACE);
    const [mine] = await openAccess(page, pageErrors, networkBoard, [
      ["*", ADA, "all"],
      ["*", "people", "read"],
    ]);
    const lasting = ["--expires", "30d", "--json"];
    const other = JSON.parse(await networkBoard.grant("*", GRACE, "all", lasting)).id;
    const own = row(page, "Whole board", ADA);
    await expect(row(page, "Whole board", GRACE)).toHaveCount(0);
    await setHidden(page, true);
    await setHidden(page, false);
    await expect(row(page, "Whole board", GRACE)).toBeVisible();

    let asked;
    let confirm;
    if (action === "removed") {
      await own.getByRole("button", { name: /^Remove access/ }).click();
      await removal(page).getByRole("button", { name: "Remove", exact: true }).click();
      asked = removal(page);
      confirm = asked.getByRole("button", { name: "Yes, remove" });
    } else {
      await own.getByRole("button", { name: /^Change access/ }).click();
      await can(page).selectOption("Read only");
      await page.clock.runFor(500);
      await save(page).click();
      asked = confirmation(page);
      confirm = asked.getByRole("button", { name: "Yes, save" });
    }
    await expect(asked).toContainText(/From .+, nobody will manage/);
    await boardName(asked).fill("general");

    await networkBoard.ungrant(other);
    pageErrors.allow(409, `/v1/boards/general/grants/${mine}`);
    await confirm.click();
    await page.clock.runFor(500);

    await expect(asked).toContainText("Access changed while you were confirming.");
    await expect(asked).toContainText("Nobody will manage the whole board.");
    await expect(boardName(asked)).toHaveValue("");
    await expect(confirm).toBeDisabled();
    await expect(own).toContainText("Manage");
    await boardName(asked).fill("general");
    await confirm.click();
    await expect(saved(page)).toBeVisible();
  });
}
