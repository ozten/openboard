import { channels, expect, expectLive, openLink, shot, test, threadList } from "./fixtures.js";

const ADA = "ada@example.com";
const GRACE = "grace@example.com";

const accessLink = (page) => channels(page).getByRole("link", { name: "Access", exact: true });
const group = (page, title) => threadList(page).getByRole("region", { name: title, exact: true });
const answer = (page) => threadList(page).getByRole("status").filter({ hasText: / can |no access|'s agent|without the profile/ });
const note = (page) => threadList(page).getByText("Wider grants that you do not manage may also apply here.");
const nothing = (page) => threadList(page).getByText("You do not manage access on this board.");

async function signInAs(page, pageErrors, board, grants) {
  const link = await board.signInLink(ADA);
  for (const [pattern, who, verbs, options] of grants) {
    await board.grant(pattern, who, verbs, options);
  }
  pageErrors.allow(401, "/v1/web/session");
  await openLink(page, link);
  await expectLive(page);
}

async function check(page, name, channel) {
  await threadList(page).getByRole("combobox", { name: "Person or agent" }).fill(name);
  await threadList(page).getByRole("combobox", { name: "Channel" }).fill(channel);
  await threadList(page).getByRole("button", { name: "Check access" }).click();
}

const suggestions = (page) =>
  page.locator("#access-names option").evaluateAll((options) => options.map((option) => option.value));

test("someone who manages the board sees its grants and checks access", async ({ page, pageErrors, networkBoard }) => {
  await networkBoard.signInLink(GRACE);
  await networkBoard.agent("reviewer");
  await signInAs(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["*", "people", "read,post,react,label"],
    ["build/", GRACE, "read,post"],
    ["build", "reviewer", "read"],
    ["hr/", "everyone", "none"],
  ]);
  await accessLink(page).click();

  await expect(page).toHaveURL(/view=access/);
  await expect(page).toHaveTitle(/^Access · /);
  await expect(accessLink(page)).toHaveAttribute("aria-current", "true");
  await expect(threadList(page).getByRole("region").getByRole("heading")).toHaveText([
    "Whole board",
    "build and everything under it",
    "build only",
    "hr and everything under it",
  ]);
  const people = group(page, "Whole board").getByRole("listitem").filter({ hasText: "All people" });
  await expect(people).toContainText("Take part");
  await expect(people).toContainText("read, post, react, label");
  await expect(people).toContainText("No end date");
  await expect(people).toContainText("Added by the operator");
  const all = group(page, "Whole board").getByRole("listitem").filter({ hasText: ADA });
  await expect(all).toContainText("every permission");
  await expect(all).not.toContainText("task.claim");
  await expect(group(page, "build and everything under it")).toContainText("Custom");
  await expect(group(page, "build only")).toContainText("Read only");
  await expect(group(page, "hr and everything under it")).toContainText("No access");
  await expect(note(page)).toBeHidden();
  await shot(page, "access-view");
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" });
  await shot(page, "access-view-dark");
  await page.emulateMedia({ colorScheme: "light" });

  await check(page, GRACE, "build/api");
  await expect(answer(page)).toContainText(`${GRACE} can read, post in build/api`);
  await expect(answer(page)).toContainText(`${GRACE}, build and everything under it: Custom (read, post)`);
  await expect(answer(page)).not.toContainText("do not manage");
  await shot(page, "access-check");
  await expect.poll(() => suggestions(page)).toEqual(expect.arrayContaining([ADA, GRACE, "reviewer"]));

  await check(page, ADA, "build");
  await expect(answer(page)).toContainText(`${ADA} can do everything in build`);
  await expect(answer(page)).toContainText(`${ADA}, Whole board: Manage (every permission)`);

  await check(page, GRACE, "hr/payroll");
  await expect(answer(page)).toContainText(`${GRACE} has no access to hr/payroll`);

  await check(page, `${ADA}/worker`, "build");
  await expect(answer(page)).toHaveText(
    `${ADA}/worker is ${ADA}'s agent. It can do at most what ${ADA} can, and its token may allow less.`,
  );

  await check(page, "reviewer/nightly", "build");
  await expect(answer(page)).toHaveText("Type the agent's name without the profile, reviewer.");

  pageErrors.allow(404, "/v1/boards/general/explain");
  await check(page, "<img src=x onerror=alert(1)>", "build");
  await expect(threadList(page).getByRole("alert")).toContainText("<img src=x onerror=alert(1)>");
  await expect(threadList(page).locator("img")).toHaveCount(0);
  await expect(answer(page)).toHaveCount(0);

  await page.reload();
  await expect(group(page, "Whole board")).toBeVisible();
});

test("someone who manages one area sees it, a note, and can check access there", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await networkBoard.signInLink(GRACE);
  await signInAs(page, pageErrors, networkBoard, [
    ["*", GRACE, "read"],
    ["build/", ADA, "read,post,grant.manage"],
    ["docs/", GRACE, "read,post"],
  ]);
  await accessLink(page).click();

  await expect(threadList(page).getByRole("region").getByRole("heading")).toHaveText(["build and everything under it"]);
  await expect(note(page)).toBeVisible();

  await check(page, GRACE, "build/api");
  await expect(answer(page)).toContainText(`${GRACE} can read in build/api`);
  await expect(answer(page)).toContainText("Decided by grants that you do not manage.");
  await shot(page, "access-check-area");

  pageErrors.allow(403, "/v1/boards/general/explain");
  await check(page, GRACE, "docs");
  await expect(threadList(page).getByRole("alert")).toContainText("needs grant.manage in that channel");
  await expect(answer(page)).toHaveCount(0);
});

test("someone who manages nothing has no link", async ({ page, pageErrors, networkBoard }) => {
  const listed = page.waitForResponse((response) => response.url().endsWith("/grants"));
  await signInAs(page, pageErrors, networkBoard, [["*", ADA, "read,post"]]);
  await listed;
  await expect(accessLink(page)).toBeHidden();

  await page.goto(new URL("/?view=access", page.url()).href);
  await expect(nothing(page)).toBeVisible();
  await expect(accessLink(page)).toBeHidden();
  await expect(threadList(page).getByRole("button", { name: "Check access" })).toBeHidden();
  await expect(threadList(page).getByRole("alert")).toHaveCount(0);
});

test("a local board has no link", async ({ page, localBoard }) => {
  const asked = [];
  page.on("request", (request) => asked.push(new URL(request.url()).pathname));
  await page.goto(`${localBoard.url}/?view=access`);
  await expectLive(page);

  await expect(nothing(page)).toBeVisible();
  await expect(accessLink(page)).toBeHidden();
  expect(asked.filter((path) => path.endsWith("/grants"))).toEqual([]);
});

test("on a phone the access view fills the screen", async ({ page, pageErrors, networkBoard }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await signInAs(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["build/", "agents", "read,post"],
  ]);
  await accessLink(page).click();

  await expect(group(page, "Whole board")).toBeVisible();
  await expect(threadList(page).getByRole("heading", { name: "Access", exact: true })).toBeFocused();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  await shot(page, "access-view-phone");
  await threadList(page).getByRole("link", { name: /Channels$/ }).click();
  await expect(accessLink(page)).toBeVisible();
});

test("an expired grant is shown as expired", async ({ page, pageErrors, networkBoard }) => {
  await signInAs(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  await networkBoard.grant("docs/", "agents", "read", ["--expires", "1s"]);
  await page.waitForTimeout(1500);
  await accessLink(page).click();

  const expired = group(page, "docs and everything under it").getByRole("listitem");
  await expect(expired).toContainText("Expired ");
  await expect(expired).toHaveClass(/expired/);
  await expect(expired.getByRole("button", { name: /^Change access/ })).toHaveCount(0);
  await expect(expired.getByRole("button", { name: /^Remove access/ })).toBeVisible();
});

const setHidden = (page, hidden) =>
  page.evaluate((value) => {
    Object.defineProperty(document, "hidden", { value, configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  }, hidden);

test("the grants are read again when the tab becomes visible", async ({ page, pageErrors, networkBoard }) => {
  await signInAs(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  await accessLink(page).click();
  await expect(group(page, "Whole board")).toBeVisible();

  await setHidden(page, true);
  await networkBoard.grant("docs/", "agents", "read");
  await expect(group(page, "docs and everything under it")).toHaveCount(0);
  await setHidden(page, false);

  await expect(group(page, "docs and everything under it")).toContainText("All agents");
});

test("a board the person does not manage has no link", async ({ page, pageErrors, networkBoard }) => {
  await networkBoard.signInLink(GRACE);
  await signInAs(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["*", GRACE, "all", ["--board", "other"]],
    ["*", ADA, "read", ["--board", "other"]],
  ]);
  await accessLink(page).click();
  await expect(group(page, "Whole board")).toBeVisible();

  await page.getByRole("combobox", { name: "Board" }).selectOption("other");

  await expect(nothing(page)).toBeVisible();
  await expect(accessLink(page)).toBeHidden();
  await expect(threadList(page).getByRole("region")).toHaveCount(0);
  await expect(threadList(page).getByRole("button", { name: "Check access" })).toBeHidden();
});

test("an open access view reads the grants again every minute", async ({ page, pageErrors, networkBoard }) => {
  await page.clock.install();
  await signInAs(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  await accessLink(page).click();
  await expect(group(page, "Whole board")).toBeVisible();

  await networkBoard.grant("docs/", "agents", "read");
  await page.clock.fastForward(61_000);

  await expect(group(page, "docs and everything under it")).toContainText("All agents");
});

test("a refused check reads the grants again", async ({ page, pageErrors, networkBoard }) => {
  await networkBoard.signInLink(GRACE);
  await signInAs(page, pageErrors, networkBoard, [
    ["*", ADA, "read"],
    ["build/", ADA, "read,grant.manage"],
  ]);
  const { id } = JSON.parse(await networkBoard.grant("docs/", ADA, "read,grant.manage", ["--json"]));
  await accessLink(page).click();
  await expect(group(page, "docs and everything under it")).toBeVisible();

  await networkBoard.ungrant(id);
  pageErrors.allow(403, "/v1/boards/general/explain");
  await check(page, GRACE, "docs");

  await expect(group(page, "docs and everything under it")).toHaveCount(0);
  await expect(threadList(page).getByRole("alert")).toContainText("needs grant.manage in that channel");
});

test("a check still pending when the grants change is answered", async ({ page, pageErrors, networkBoard }) => {
  await signInAs(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  await accessLink(page).click();
  await expect(group(page, "Whole board")).toBeVisible();

  let release;
  const held = new Promise((resolve) => (release = resolve));
  await page.route("**/explain?*", async (route) => {
    await held;
    await route.continue();
  });
  await check(page, ADA, "build");

  await networkBoard.grant("docs/", "agents", "read");
  await setHidden(page, true);
  await setHidden(page, false);
  await expect(group(page, "docs and everything under it")).toBeVisible();
  release();

  await expect(answer(page)).toContainText(`${ADA} can do everything in build`);
});

test("a slow or failing grants read does not hold up the channel", async ({ page, pageErrors, networkBoard }) => {
  const bot = await networkBoard.agent("bot");
  const link = await networkBoard.signInLink(ADA);
  await networkBoard.grant("*", "bot");
  await networkBoard.grant("*", ADA, "all");
  await bot.post("build", "Ship it");

  let release;
  const held = new Promise((resolve) => (release = resolve));
  await page.route(
    "**/grants",
    async (route) => {
      await held;
      await route.fulfill({ status: 503, json: { error: { code: "unavailable", message: "Grants are busy." } } });
    },
    { times: 1 },
  );
  pageErrors.allow(401, "/v1/web/session");
  pageErrors.allow(503, "/v1/boards/general/grants");
  await openLink(page, link);

  await expect(threadList(page).getByRole("link", { name: /Ship it/ })).toBeVisible();
  await expect(accessLink(page)).toBeHidden();
  release();

  await expect(page.getByRole("alert").filter({ hasText: "Grants are busy." })).toBeVisible();
  await expect(accessLink(page)).toBeVisible({ timeout: 15_000 });
});
