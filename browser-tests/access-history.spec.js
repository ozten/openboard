import { channels, expect, expectLive, openLink, shot, test, threadList } from "./fixtures.js";

const ADA = "ada@example.com";
const GRACE = "grace@example.com";

const pane = (page) => threadList(page);
const toggle = (page) => pane(page).getByRole("button", { name: /^(Show|Hide) history$/ });
const history = (page) => pane(page).getByRole("region", { name: "History" });
const entries = (page) => history(page).getByRole("listitem");
const older = (page) => history(page).getByRole("button", { name: "Show older" });
const accessLink = (page) => channels(page).getByRole("link", { name: "Access", exact: true });

const setHidden = (page, hidden) =>
  page.evaluate((value) => {
    Object.defineProperty(document, "hidden", { value, configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  }, hidden);

async function signInAs(page, pageErrors, board, grants) {
  const link = await board.signInLink(ADA);
  const ids = [];
  for (const [pattern, grantee, verbs, options = []] of grants) {
    ids.push(JSON.parse(await board.grant(pattern, grantee, verbs, [...options, "--json"])).id);
  }
  pageErrors.allow(401, "/v1/web/session");
  await openLink(page, link);
  await expectLive(page);
  return ids;
}

async function openAccess(page, pageErrors, board, grants) {
  const ids = await signInAs(page, pageErrors, board, grants);
  await accessLink(page).click();
  await expect(toggle(page)).toBeVisible();
  return ids;
}

async function refresh(page) {
  await setHidden(page, true);
  await setHidden(page, false);
}

test("the history tells what happened, and follows a change", async ({ page, pageErrors, networkBoard }) => {
  await networkBoard.signInLink(GRACE);
  const [, id] = await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["build/", "agents", "read"],
  ]);
  await networkBoard.ungrant(id);
  await expect(toggle(page)).toHaveAttribute("aria-expanded", "false");
  await expect(entries(page)).toHaveCount(0);

  await toggle(page).click();
  await expect(history(page).getByRole("button", { name: "Hide history" })).toHaveAttribute("aria-expanded", "true");
  await expect(entries(page)).toHaveText([
    /^The operator removed access for All agents in build and everything under it \(Read only\)\. /,
    /^The operator gave All agents Read only in build and everything under it\. /,
    /^The operator gave ada@example\.com Manage on the whole board\. /,
  ]);
  await expect(older(page)).toBeHidden();

  await refresh(page);
  await pane(page).getByRole("button", { name: "Give access" }).click();
  const form = pane(page).getByRole("form", { name: "Give access" });
  await form.getByRole("combobox", { name: "Who" }).fill(GRACE);
  await form.getByRole("combobox", { name: "Channel" }).fill("build");
  await form.getByRole("combobox", { name: "Can" }).selectOption("Read only");
  await form.getByRole("combobox", { name: "Until" }).selectOption("7");
  await form.getByRole("button", { name: "Save" }).click();
  await expect(entries(page).first()).toContainText(
    `${ADA} gave ${GRACE} Read only in build and everything under it, until `,
  );
  await pane(page).getByRole("button", { name: `Change access for ${GRACE}, build and everything under it` }).click();
  const change = pane(page).getByRole("form", { name: "Change access" });
  await change.getByRole("combobox", { name: "Can" }).selectOption("Take part");
  await change.getByRole("combobox", { name: "Until" }).selectOption("none");
  await change.getByRole("button", { name: "Save" }).click();
  await expect(entries(page).first()).toContainText(
    `${ADA} changed access for ${GRACE} in build and everything under it: Read only to Take part; now without an end date.`,
  );
  await expect(entries(page)).toHaveCount(5);

  await toggle(page).scrollIntoViewIfNeeded();
  await entries(page).last().scrollIntoViewIfNeeded();
  await shot(page, "access-history");
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" });
  await shot(page, "access-history-dark");
  await page.emulateMedia({ colorScheme: "light" });
  await page.setViewportSize({ width: 390, height: 844 });
  await entries(page).last().scrollIntoViewIfNeeded();
  await shot(page, "access-history-phone");
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
});

test("older entries stay shown, in place, when newer ones arrive", async ({ page, pageErrors, networkBoard }) => {
  const grants = [["*", ADA, "all"]];
  for (let n = 10; n < 62; n += 1) {
    grants.push([`c${n}`, "agents", "read"]);
  }
  await openAccess(page, pageErrors, networkBoard, grants);
  await toggle(page).click();
  await expect(entries(page)).toHaveCount(50);

  await older(page).focus();
  await older(page).press("Enter");
  await expect(entries(page)).toHaveCount(53);
  await expect(older(page)).toBeHidden();
  await expect(entries(page).nth(50)).toBeFocused();

  await entries(page).nth(40).scrollIntoViewIfNeeded();
  const before = await entries(page).nth(40).boundingBox();
  await networkBoard.grant("newer", "agents", "read");
  await refresh(page);
  await expect(entries(page)).toHaveCount(54);
  await expect(entries(page).first()).toContainText("in newer only");
  await expect(entries(page).nth(51)).toBeFocused();
  const after = await entries(page).nth(41).boundingBox();
  expect(Math.abs(after.y - before.y)).toBeLessThan(2);
});

test("a history that cannot be read says so", async ({ page, pageErrors, networkBoard }) => {
  await openAccess(page, pageErrors, networkBoard, [["*", ADA, "all"]]);
  await page.route("**/grants/history", (route) =>
    route.fulfill({ status: 503, json: { error: { code: "busy", message: "The board is busy." } } }),
  );
  pageErrors.allow(503, "/v1/boards/general/grants/history");
  await toggle(page).click();
  await expect(history(page).getByRole("status")).toHaveText("The history could not be loaded. The board is busy.");
  await page.unroute("**/grants/history");
  await refresh(page);
  await expect(entries(page)).toHaveCount(1);
  await expect(history(page).getByRole("status")).toBeEmpty();
});

test("the history is closed again on another board", async ({ page, pageErrors, networkBoard }) => {
  await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["*", ADA, "all", ["--board", "other"]],
  ]);
  await toggle(page).click();
  await expect(entries(page)).toHaveCount(1);
  await page.getByRole("combobox", { name: "Board" }).selectOption("other");
  await expect(toggle(page)).toHaveAttribute("aria-expanded", "false");
  await expect(entries(page)).toHaveCount(0);
});

// ----- A private channel ---------------------------------------------------

const MEMBER = [["*", ADA, "read,post,create"]];
const threadForm = (page) => page.getByRole("form", { name: "Start a thread" });
const privateBox = (page) => threadForm(page).getByRole("checkbox", { name: "Private" });
const post = (page) => threadForm(page).getByRole("button", { name: "Post thread" });
const text = (page) => threadForm(page).getByRole("textbox", { name: "Message" });
const channelField = (page) => threadForm(page).getByRole("textbox", { name: "Channel" });
const problem = (page) => threadForm(page).getByRole("alert");
const sent = (page) => page.getByRole("group", { name: "Messages" });

async function compose(page, channel, message) {
  await channels(page).getByRole("button", { name: "New channel" }).click();
  await channelField(page).fill(channel);
  await privateBox(page).check();
  await text(page).fill(message);
}

/** The writes the page sends, as "channels" and "messages". */
function writes(page) {
  const seen = [];
  page.on("request", (request) => {
    const { pathname } = new URL(request.url());
    const found = request.method() === "POST" && pathname.match(/\/(channels|messages)$/);
    if (found) {
      seen.push(found[1]);
    }
  });
  return seen;
}

const busy = { status: 503, json: { error: { code: "busy", message: "The board is busy." } } };
const CHANNELS = "/v1/boards/general/channels";
const MESSAGES = "/v1/boards/general/messages";

test("a private channel is made and then posted to", async ({ page, pageErrors, networkBoard }) => {
  await signInAs(page, pageErrors, networkBoard, MEMBER);
  await expect(accessLink(page)).toBeHidden();
  const seen = writes(page);
  await compose(page, "plans", "Only for us.");
  await expect(threadForm(page)).toContainText("Only you and your agents can use it");
  await shot(page, "private-channel-form");
  await post(page).click();

  await expect(sent(page)).toContainText("Only for us.");
  expect(seen).toEqual(["channels", "messages"]);
  await expect(channels(page).getByRole("link", { name: /plans/ })).toBeVisible();
  await expect(accessLink(page)).toBeVisible();

  await page.getByRole("button", { name: "New thread" }).click();
  await expect(privateBox(page)).toBeDisabled();
  await expect(privateBox(page)).not.toBeChecked();
  await expect(threadForm(page)).toContainText("plans already exists, so it cannot be made private.");
});

test("a message that fails after the channel was made is retried alone", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await signInAs(page, pageErrors, networkBoard, MEMBER);
  const seen = writes(page);
  await page.route(`**${MESSAGES}`, (route) => route.fulfill(busy));
  pageErrors.allow(503, MESSAGES);
  await compose(page, "plans", "Only for us.");
  await post(page).click();

  await expect(problem(page)).toContainText(
    "The private channel plans exists, but the message was not posted: The board is busy.",
  );
  await expect(text(page)).toHaveValue("Only for us.");
  await expect(privateBox(page)).toBeChecked();
  await expect(privateBox(page)).toBeDisabled();
  await expect(channels(page).getByRole("link", { name: /plans/ })).toBeVisible();
  await shot(page, "private-channel-failed");

  await page.unroute(`**${MESSAGES}`);
  await post(page).click();
  await expect(sent(page)).toContainText("Only for us.");
  expect(seen).toEqual(["channels", "messages", "messages"]);
});

test("someone without post there is told the channel was made", async ({ page, pageErrors, networkBoard }) => {
  await signInAs(page, pageErrors, networkBoard, [["*", ADA, "read,create"]]);
  pageErrors.allow(403, MESSAGES);
  await compose(page, "plans", "Only for us.");
  await post(page).click();
  await expect(problem(page)).toContainText("The private channel plans exists, but the message was not posted");
  await expect(text(page)).toHaveValue("Only for us.");
});

test("someone who may not create there is told so, and nothing is posted", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await signInAs(page, pageErrors, networkBoard, [["*", ADA, "read,post"]]);
  const seen = writes(page);
  pageErrors.allow(403, CHANNELS);
  await compose(page, "plans", "Only for us.");
  await post(page).click();
  await expect(problem(page)).toContainText("The private channel was not created: ");
  await expect(text(page)).toHaveValue("Only for us.");
  expect(seen).toEqual(["channels"]);
});

test("a lost answer is checked before anything is posted", async ({ page, pageErrors, networkBoard }) => {
  await signInAs(page, pageErrors, networkBoard, MEMBER);
  const seen = writes(page);
  await page.route(`**${CHANNELS}`, async (route) => {
    if (route.request().method() !== "POST") {
      return route.continue();
    }
    await route.fetch();
    return route.fulfill(busy);
  });
  pageErrors.allow(503, CHANNELS);
  await compose(page, "plans", "Only for us.");
  await post(page).click();
  await expect(sent(page)).toContainText("Only for us.");
  expect(seen).toEqual(["channels", "messages"]);
});

for (const status of [503, 429]) {
  test(`a creation answered ${status} posts nothing until it is made`, async ({ page, pageErrors, networkBoard }) => {
  await signInAs(page, pageErrors, networkBoard, MEMBER);
  const seen = writes(page);
  await page.route(`**${CHANNELS}`, (route) =>
    route.request().method() === "POST" ? route.fulfill({ ...busy, status }) : route.continue(),
  );
  pageErrors.allow(status, CHANNELS);
  pageErrors.allow(403, "/v1/boards/general/grants");
  await compose(page, "plans", "Only for us.");
  await post(page).click();
  await expect(problem(page)).toContainText("did not confirm that plans was created private");
  await expect(text(page)).toHaveValue("Only for us.");
  expect(seen).toEqual(["channels"]);
  await expect(privateBox(page)).toBeChecked();
  await expect(threadForm(page)).toContainText("has not confirmed that plans was created private");
  await expect(threadForm(page)).not.toContainText("Only you and your agents");

  await page.unroute(`**${CHANNELS}`);
  pageErrors.allow(403, "/v1/boards/general/grants");
  await post(page).click();
  await expect(sent(page)).toContainText("Only for us.");
  expect(seen).toEqual(["channels", "channels", "messages"]);
});
}

for (const answer of ["refused", "lost"]) {
  test(`a channel someone else made meanwhile gets no message when the answer is ${answer}`, async ({
    page,
    pageErrors,
    networkBoard,
  }) => {
    const bot = await networkBoard.agent("bot");
    await networkBoard.grant("*", "bot", "read,post,create");
    await signInAs(page, pageErrors, networkBoard, MEMBER);
    const seen = writes(page);
    await page.route(`**${CHANNELS}`, async (route) => {
      if (route.request().method() !== "POST") {
        return route.continue();
      }
      await bot.post("plans", { text: "Open to all." });
      return answer === "lost" ? route.fulfill(busy) : route.continue();
    });
    pageErrors.allow(answer === "lost" ? 503 : 409, CHANNELS);
    await compose(page, "plans", "Only for us.");
    await post(page).click();

    await expect(problem(page)).toBeVisible();
    await expect(text(page)).toHaveValue("Only for us.");
    // The list now has the channel, and Private cannot stay ticked.
    await expect(privateBox(page)).toBeDisabled({ timeout: 10_000 });
    if (answer === "lost") {
      await page.unroute(`**${CHANNELS}`);
      pageErrors.allow(409, CHANNELS);
      await post(page).click();
      await expect(problem(page)).toContainText("The private channel was not created");
    }
    await expect(privateBox(page)).not.toBeChecked();
    await post(page).click();
    await expect(threadForm(page).getByRole("button", { name: "Give up on private" })).toBeFocused();
    expect(seen).not.toContain("messages");
  });
}

test("a channel that appears while writing is not posted to until Private is given up", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  const bot = await networkBoard.agent("bot");
  await networkBoard.grant("*", "bot", "read,post,create");
  await signInAs(page, pageErrors, networkBoard, MEMBER);
  const seen = writes(page);
  await compose(page, "plans", "Only for us.");
  await bot.post("plans", { text: "Open to all." });

  await expect(privateBox(page)).toBeDisabled();
  await expect(privateBox(page)).not.toBeChecked();
  await expect(threadForm(page)).toContainText("You asked for a private channel, so nothing is posted there.");
  await text(page).press("Control+Enter");
  const drop = threadForm(page).getByRole("button", { name: "Give up on private" });
  await expect(drop).toBeFocused();
  expect(seen).toEqual([]);

  await channelField(page).fill("plans-2");
  await expect(privateBox(page)).toBeChecked();
  await channelField(page).fill("plans");
  await drop.click();
  await post(page).click();
  await expect(sent(page)).toContainText("Only for us.");
  expect(seen).toEqual(["messages"]);
});

test("a local board offers no private channel", async ({ page, localBoard }) => {
  await page.goto(localBoard.url);
  await channels(page).getByRole("button", { name: "New channel" }).click();
  await expect(threadForm(page)).toBeVisible();
  await expect(privateBox(page)).toBeHidden();
});

async function failOnce(page, pageErrors) {
  await page.route(`**${MESSAGES}`, (route) => route.fulfill(busy));
  pageErrors.allow(503, MESSAGES);
  await compose(page, "plans", "Only for us.");
  await post(page).click();
  await expect(problem(page)).toContainText("was not posted: The board is busy.");
  await page.unroute(`**${MESSAGES}`);
}

test("access given to others meanwhile is shown, and accepted only as shown", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await networkBoard.agent("bot");
  await signInAs(page, pageErrors, networkBoard, MEMBER);
  const seen = writes(page);
  await failOnce(page, pageErrors);
  await networkBoard.grant("plans", "agents", "read");

  await post(page).click();
  await expect(problem(page)).toContainText("Others have access to plans now, so the message was not posted.");
  await expect(threadForm(page)).toContainText("All agents: Read only (plans only).");
  const anyway = threadForm(page).getByRole("button", { name: "Post anyway" });
  await expect(anyway).toBeVisible();
  await shot(page, "private-channel-others");
  await post(page).click();
  await expect(problem(page)).toContainText("Others have access to plans now");

  await networkBoard.grant("plans/", "people", "read");
  await anyway.click();
  await expect(threadForm(page)).toContainText("All people: Read only (plans and everything under it)");
  expect(seen).toEqual(["channels", "messages"]);

  await anyway.click();
  await expect(sent(page)).toContainText("Only for us.");
  expect(seen).toEqual(["channels", "messages", "messages"]);
});

async function othersShown(page, pageErrors, networkBoard) {
  await networkBoard.agent("bot");
  await signInAs(page, pageErrors, networkBoard, MEMBER);
  const seen = writes(page);
  await failOnce(page, pageErrors);
  await networkBoard.grant("plans", "agents", "read");
  await post(page).click();
  await expect(problem(page)).toContainText("Others have access to plans now");
  return seen;
}

test("Post anyway covers one message, also when that one fails", async ({ page, pageErrors, networkBoard }) => {
  const seen = await othersShown(page, pageErrors, networkBoard);
  const anyway = threadForm(page).getByRole("button", { name: "Post anyway" });

  await page.route(`**${MESSAGES}`, (route) => route.fulfill(busy));
  pageErrors.allow(503, MESSAGES);
  await anyway.click();
  await expect(problem(page)).toContainText("The channel plans exists, but the message was not posted");
  await page.unroute(`**${MESSAGES}`);
  await expect(threadForm(page)).toContainText("All agents: Read only (plans only).");
  await expect(threadForm(page)).not.toContainText("private channel plans was created");
  await expect(anyway).toBeVisible();

  await text(page).fill("Something else.");
  await post(page).click();
  await expect(problem(page)).toContainText("Others have access to plans now, so the message was not posted.");
  await expect(post(page)).toBeEnabled();
  expect(seen).toEqual(["channels", "messages", "messages"]);
});

test("Post anyway with nothing to post accepts nothing", async ({ page, pageErrors, networkBoard }) => {
  const seen = await othersShown(page, pageErrors, networkBoard);
  const anyway = threadForm(page).getByRole("button", { name: "Post anyway" });

  for (const nothing of ["", "  "]) {
    await text(page).fill(nothing);
    await anyway.click();
    await text(page).fill("Written afterwards.");
    await post(page).click();
    await expect(problem(page)).toContainText("Others have access to plans now");
    await expect(post(page)).toBeEnabled();
  }
  expect(seen).toEqual(["channels", "messages"]);
});

test("Private asked for an existing channel is remembered", async ({ page, pageErrors, networkBoard }) => {
  const bot = await networkBoard.agent("bot");
  await networkBoard.grant("*", "bot", "read,post,create");
  await bot.post("lobby", { text: "Already here." });
  await signInAs(page, pageErrors, networkBoard, MEMBER);
  await expect(channels(page).getByRole("link", { name: /lobby/ })).toBeVisible();
  const seen = writes(page);
  await compose(page, "", "Only for us.");
  await privateBox(page).check();
  await channelField(page).fill("lobby");
  await channelField(page).press("Tab");
  await channelField(page).fill("plans");
  await privateBox(page).uncheck();
  await channelField(page).fill("lobby");

  await expect(threadForm(page)).toContainText("You asked for a private channel, so nothing is posted there.");
  await post(page).click();
  await expect(threadForm(page).getByRole("button", { name: "Give up on private" })).toBeFocused();
  expect(seen).toEqual([]);
});

test("what was meant to be private stays so while another channel is written to", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await signInAs(page, pageErrors, networkBoard, MEMBER);
  const seen = writes(page);
  await failOnce(page, pageErrors);
  await channelField(page).fill("other");
  await privateBox(page).uncheck();
  await channelField(page).fill("plans");
  await expect(privateBox(page)).toBeChecked();

  const { grants } = await page.evaluate(async () => (await fetch("/v1/boards/general/grants")).json());
  for (const grant of grants.filter((grant) => grant.pattern === "plans/")) {
    await networkBoard.ungrant(grant.id);
  }
  // Nothing is left that the person manages.
  pageErrors.allow(403, "/v1/boards/general/grants");
  pageErrors.allow(403, "/v1/boards/general/grants");
  pageErrors.allow(403, "/v1/boards/general/grants");
  for (let press = 0; press < 2; press += 1) {
    await post(page).click();
    await expect(problem(page)).toContainText("plans is no longer known to be private");
    await expect(post(page)).toBeEnabled();
  }
  expect(seen).toEqual(["channels", "messages"]);
  await expect(threadForm(page).getByRole("button", { name: "Give up on private" })).toBeVisible();
});

test("focus stays in the form when Private is taken from under it", async ({ page, pageErrors, networkBoard }) => {
  const bot = await networkBoard.agent("bot");
  await networkBoard.grant("*", "bot", "read,post,create");
  await signInAs(page, pageErrors, networkBoard, MEMBER);
  await compose(page, "plans", "Only for us.");
  await privateBox(page).focus();
  await bot.post("plans", { text: "Open to all." });
  await expect(privateBox(page)).toBeDisabled();
  await expect(channelField(page)).toBeFocused();
});

test("older entries that cannot be continued start over from the newest", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  const grants = [["*", ADA, "all"]];
  for (let n = 10; n < 62; n += 1) {
    grants.push([`c${n}`, "agents", "read"]);
  }
  await openAccess(page, pageErrors, networkBoard, grants);
  await toggle(page).click();
  await expect(entries(page)).toHaveCount(50);
  await page.route("**/grants/history?cursor=*", (route) =>
    route.fulfill({ status: 400, json: { error: { code: "invalid_cursor", message: "No such cursor." } } }),
  );
  pageErrors.allow(400, "/v1/boards/general/grants/history");
  await networkBoard.grant("newer", "agents", "read");
  await older(page).click();
  await expect(entries(page).first()).toContainText("in newer only");
  await expect(entries(page)).toHaveCount(50);
  await expect(history(page).getByRole("status")).toBeEmpty();
});

test("the history goes when the person manages nothing any more", async ({ page, pageErrors, networkBoard }) => {
  const [mine] = await openAccess(page, pageErrors, networkBoard, [
    ["*", ADA, "all"],
    ["*", "people", "read"],
  ]);
  await toggle(page).click();
  await expect(entries(page)).toHaveCount(2);
  await networkBoard.ungrant(mine);
  await refresh(page);
  await expect(pane(page).getByText("You do not manage access on this board.")).toBeVisible();
  await expect(page.locator("#access-history-list li")).toHaveCount(0);
});
