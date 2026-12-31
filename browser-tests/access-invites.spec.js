// Inviting people from the Access page.

import { channels, expect, expectLive, shot, test, threadList } from "./fixtures.js";

const ADA = "ada@example.com";
const NEW = "lin@example.com";
const OKTA = { issuer: "https://example.okta.com", label: "Okta" };
const INVITES = "/v1/boards/general/person-invites";
const PREVIEW = "/v1/boards/general/grants/preview";

const pane = (page) => threadList(page);
const form = (page) => pane(page).getByRole("form", { name: "Give access" });
const who = (page) => form(page).getByRole("combobox", { name: "Who" });
const can = (page) => form(page).getByRole("combobox", { name: "Can" });
const invite = (page) => form(page).getByRole("button", { name: "Invite", exact: true });
const made = (page, email) => pane(page).getByRole("region", { name: `Invite for ${email}` });
const openInvites = (page) => pane(page).getByRole("region", { name: "Open invites" });
const row = (page, email) => openInvites(page).getByRole("listitem").filter({ hasText: email });
const cancelButton = (page, email) => openInvites(page).getByRole("button", { name: `Cancel invite for ${email}` });
const question = (page) => pane(page).getByRole("group", { name: "Confirm cancelling the invite" });
const said = (page, text) => pane(page).getByRole("status").filter({ hasText: text });

async function openAccess(page, pageErrors, board, options = {}) {
  const { grants = [], label = OKTA.label, setting = true, manager = "all" } = options;
  await board.addProvider("okta", { ...OKTA, label });
  await board.invite(ADA);
  await board.grant("*", ADA, manager);
  for (const [pattern, grantee, verbs] of grants) {
    await board.grant(pattern, grantee, verbs);
  }
  if (setting) {
    await board.managerInvites("okta", "--invite-domains", "example.com", "--invite-boards", "general");
  }
  board.signsInAs(ADA);
  pageErrors.allow(401, "/v1/web/session");
  await page.goto(board.url);
  await page.getByRole("button", { name: `Sign in with ${label}` }).click();
  await expectLive(page);
  const listed = page.waitForResponse((response) => response.url().endsWith(INVITES));
  await channels(page).getByRole("link", { name: "Access", exact: true }).click();
  await expect(pane(page).getByRole("button", { name: "Give access" })).toBeVisible();
  await listed;
}

async function fill(page, pageErrors, email, { where = "team", preset = "Take part", refused = true } = {}) {
  await pane(page).getByRole("button", { name: "Give access" }).click();
  if (refused) {
    pageErrors.allow(404, PREVIEW);
  }
  await who(page).fill(email);
  if (where === "*") {
    await form(page).getByRole("radio", { name: "Whole board" }).check();
  } else {
    await form(page).getByRole("combobox", { name: "Channel" }).fill(where);
  }
  if (preset !== "Read only") {
    if (refused) {
      pageErrors.allow(404, PREVIEW);
    }
    await can(page).selectOption(preset);
  }
}

async function send(page, pageErrors, email, options) {
  await fill(page, pageErrors, email, options);
  await invite(page).click();
  await expect(made(page, email)).toBeVisible();
}

/** Hides the tab and shows it again, which has the page read the board anew. */
async function comeBack(page) {
  for (const hidden of [true, false]) {
    await page.evaluate((value) => {
      Object.defineProperty(document, "hidden", { value, configurable: true });
      document.dispatchEvent(new Event("visibilitychange"));
    }, hidden);
  }
}

const busy = { status: 503, json: { error: { code: "unavailable", message: "The board is busy." } } };
const limited = {
  status: 429,
  json: { error: { code: "rate_limited", message: "Too many requests.", next: "retry after 60 seconds" } },
};
const already = (page) =>
  form(page).getByText("This address already has an open invite. Cancel it to make another.");
const showButton = (page, email) => openInvites(page).getByRole("button", { name: `Show message for ${email}` });

/** Holds the matching requests until `release` is called; `held` resolves when one is waiting. */
async function hold(page, url, method) {
  let release;
  let arrived;
  const gate = new Promise((resolve) => (release = resolve));
  const held = new Promise((resolve) => (arrived = resolve));
  await page.route(url, async (route) => {
    if (route.request().method() !== method) {
      return route.fallback();
    }
    arrived();
    await gate;
    return route.fallback();
  });
  return { held, release };
}

/** Another tab of the same manager, on the Access page. */
async function secondTab(context, page) {
  const other = await context.newPage();
  await other.goto(new URL("/?view=access", page.url()).href);
  await expect(other.getByRole("button", { name: "Give access" })).toBeVisible();
  return other;
}

async function cancelInvite(page, email) {
  await cancelButton(page, email).click();
  await question(page).getByRole("button", { name: "Yes, cancel invite" }).click();
  await expect(said(page, "Invite cancelled.")).toBeVisible();
}

async function dark(page, name) {
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" });
  await shot(page, name);
  await page.emulateMedia({ colorScheme: "light" });
}

test("a manager invites a person, who signs in and has exactly that access", async ({
  page,
  context,
  pageErrors,
  signInBoard,
  newVisitor,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await openAccess(page, pageErrors, signInBoard);
  await expect(openInvites(page)).toBeHidden();

  await fill(page, pageErrors, NEW, { preset: "Read only" });
  await expect(form(page)).toContainText(
    "Nobody here has this address yet. You can invite them: they sign in with Okta, and get this access at their first sign-in.",
  );
  await expect(form(page)).not.toContainText("private channels");
  await expect(form(page)).not.toContainText("All people");
  await expect(form(page).getByRole("alert")).toHaveCount(0);
  await expect(invite(page)).toBeEnabled();
  await invite(page).scrollIntoViewIfNeeded();
  await shot(page, "invite-form");
  await dark(page, "invite-form-dark");
  await invite(page).click();

  const panel = made(page, NEW);
  await expect(panel.getByRole("heading")).toBeFocused();
  await expect(form(page)).toBeHidden();
  await expect(panel).toContainText("The board sends no email. Send this to them yourself.");
  const message = panel.getByRole("textbox", { name: "Message to send" });
  await expect(message).not.toBeEditable();
  await expect(message).toHaveValue(
    new RegExp(
      `^You're invited to general on Openboard\\. Open ${signInBoard.url} and choose “Sign in with Okta”, ` +
        `using ${NEW}\\. The invite is open until .+\\.$`,
    ),
  );
  await panel.getByRole("button", { name: "Copy" }).click();
  await expect(panel).toContainText("Copied.");
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(await message.inputValue());
  await shot(page, "invite-message");
  await dark(page, "invite-message-dark");

  const listed = row(page, NEW);
  await expect(listed).toContainText("team and everything under it");
  await expect(listed).toContainText("Read only");
  await expect(listed).toContainText(`Invited by ${ADA}`);
  await expect(listed).toContainText("Open until ");
  await expect(listed).not.toContainText("Access until");
  await openInvites(page).scrollIntoViewIfNeeded();
  await shot(page, "invite-list");
  await panel.getByRole("button", { name: "Done" }).click();
  await expect(panel).toHaveCount(0);
  await expect(pane(page).getByRole("button", { name: "Give access" })).toBeFocused();

  const visitor = await newVisitor();
  await signInBoard.standIn(visitor.context());
  signInBoard.signsInAs(NEW);
  pageErrors.allow(401, "/v1/web/session");
  await visitor.goto(signInBoard.url);
  await visitor.getByRole("button", { name: "Sign in with Okta" }).click();
  await expectLive(visitor);
  await expect(visitor.getByRole("banner")).toContainText(NEW);

  await comeBack(page);
  await expect(openInvites(page)).toBeHidden();
  const group = pane(page).getByRole("region", { name: "team and everything under it" });
  const grant = group.getByRole("listitem").filter({ hasText: NEW });
  await expect(grant).toContainText("Read only");
  await expect(grant).toContainText("No end date");
  await expect(grant).toContainText(`Added by ${ADA}`);
  await expect(pane(page).getByRole("listitem").filter({ hasText: NEW })).toHaveCount(1);
});

test("the form says what an invite cannot give and what comes with it", async ({ page, pageErrors, signInBoard }) => {
  await openAccess(page, pageErrors, signInBoard, {
    grants: [
      ["*", "people", "read,post"],
      ["hr/", "people", "none"],
    ],
  });

  await fill(page, pageErrors, NEW, { preset: "Lead" });
  await expect(form(page)).toContainText("They can make private channels and manage them.");
  await expect(form(page)).toContainText("They also get what All people has elsewhere:");
  await expect(form(page).getByRole("listitem")).toHaveText([
    "Whole board: Custom (read, post)",
    "hr and everything under it: No access",
  ]);
  await expect(invite(page)).toBeEnabled();

  pageErrors.allow(404, PREVIEW);
  await can(page).selectOption("Manage");
  await expect(form(page)).toContainText(
    "An invite cannot give the right to manage access. Give it after they have signed in.",
  );
  await expect(invite(page)).toBeDisabled();

  pageErrors.allow(404, PREVIEW);
  await can(page).selectOption("No access");
  await expect(form(page)).toContainText("An invite has to give some access.");
  await expect(invite(page)).toBeDisabled();

  await who(page).fill("nobody-here");
  pageErrors.allow(404, PREVIEW);
  await can(page).selectOption("Read only");
  await expect(form(page).getByRole("alert")).toContainText("no agent or person is named nobody-here");
  await expect(form(page).getByRole("button", { name: "Save", exact: true })).toBeDisabled();

  await who(page).fill(ADA);
  await expect(form(page).getByRole("alert")).toHaveCount(0);
  await expect(form(page)).not.toContainText("Nobody here");
  await expect(form(page).getByRole("button", { name: "Save", exact: true })).toBeEnabled();
});

test("with the setting off the page looks as it did", async ({ page, pageErrors, signInBoard }) => {
  await openAccess(page, pageErrors, signInBoard, { setting: false });
  await expect(openInvites(page)).toBeHidden();

  await fill(page, pageErrors, NEW);
  await expect(form(page).getByRole("alert")).toContainText(`no agent or person is named ${NEW}`);
  await expect(form(page)).not.toContainText("invite them:");
  await expect(form(page).getByRole("button", { name: "Save", exact: true })).toBeDisabled();
  await expect(invite(page)).toHaveCount(0);
});

test("a failed read of the invites leaves the rest of the page working", async ({ page, pageErrors, signInBoard }) => {
  await page.route(`**${INVITES}`, (route) => {
    pageErrors.allow(503, INVITES);
    return route.fulfill({ status: 503, json: { error: { code: "unavailable", message: "The board is busy." } } });
  });
  await openAccess(page, pageErrors, signInBoard);

  await expect(pane(page).getByRole("region", { name: "Whole board" })).toContainText(ADA);
  await expect(openInvites(page)).toBeHidden();
  await expect(pane(page).getByRole("alert")).toHaveCount(0);
});

test("an address that cannot be invited is refused, as is a second invite", async ({
  page,
  pageErrors,
  signInBoard,
}) => {
  await openAccess(page, pageErrors, signInBoard);

  await fill(page, pageErrors, "lin@elsewhere.example");
  pageErrors.allow(409, INVITES);
  await invite(page).click();
  await expect(form(page).getByRole("alert")).toContainText("this address cannot be invited here");
  await expect(form(page).getByRole("alert")).toContainText("ask the board's operator");
  await expect(invite(page)).toHaveCount(0);
  await expect(form(page).getByRole("button", { name: "Save", exact: true })).toBeDisabled();
  await form(page).getByRole("button", { name: "Cancel" }).click();

});

test("an address with an open invite cannot be invited until that one is cancelled", async ({
  page,
  context,
  pageErrors,
  signInBoard,
}) => {
  await openAccess(page, pageErrors, signInBoard);
  await fill(page, pageErrors, NEW);
  await expect(invite(page)).toBeEnabled();

  const other = await secondTab(context, page);
  await send(other, pageErrors, NEW);
  await other.close();

  pageErrors.allow(409, INVITES);
  pageErrors.allow(404, PREVIEW);
  await invite(page).click();
  await expect(already(page)).toBeVisible();
  await expect(invite(page)).toBeDisabled();
  await expect(openInvites(page).getByRole("listitem")).toHaveCount(1);

  pageErrors.allow(404, PREVIEW);
  await cancelInvite(page, NEW);
  await expect(already(page)).toHaveCount(0);
  await expect(invite(page)).toBeEnabled();

  await invite(page).click();
  await expect(made(page, NEW)).toBeVisible();
  await fill(page, pageErrors, NEW.toUpperCase());
  await expect(already(page)).toBeVisible();
  await expect(invite(page)).toBeDisabled();
});

test("an invite is cancelled after asking once more, also when it is already gone", async ({
  page,
  context,
  pageErrors,
  signInBoard,
}) => {
  await openAccess(page, pageErrors, signInBoard);
  await send(page, pageErrors, NEW);

  await cancelButton(page, NEW).click();
  await expect(question(page)).toContainText(`Cancel the invite for ${NEW}? They will not be able to use it.`);
  await expect(question(page).getByRole("button", { name: "Keep it" })).toBeFocused();
  await question(page).scrollIntoViewIfNeeded();
  await shot(page, "invite-cancel");
  await dark(page, "invite-cancel-dark");
  await question(page).getByRole("button", { name: "Keep it" }).click();
  await expect(question(page)).toHaveCount(0);
  await expect(cancelButton(page, NEW)).toBeFocused();

  await cancelButton(page, NEW).click();
  await question(page).getByRole("button", { name: "Yes, cancel invite" }).click();
  await expect(said(page, "Invite cancelled.")).toBeVisible();
  await expect(openInvites(page)).toBeHidden();
  await expect(made(page, NEW)).toHaveCount(0);
  await expect(pane(page).getByRole("button", { name: "Give access" })).toBeFocused();

  await send(page, pageErrors, NEW);
  await cancelButton(page, NEW).click();
  const other = await context.newPage();
  await other.goto(new URL("/?view=access", page.url()).href);
  await cancelButton(other, NEW).click();
  await question(other).getByRole("button", { name: "Yes, cancel invite" }).click();
  await expect(said(other, "Invite cancelled.")).toBeVisible();
  await other.close();

  await page.route(`**${INVITES}/*`, (route) => {
    pageErrors.allow(404, new URL(route.request().url()).pathname);
    return route.continue();
  });
  await question(page).getByRole("button", { name: "Yes, cancel invite" }).click();
  await expect(said(page, "That invite was used or ended meanwhile.")).toBeVisible();
  await expect(openInvites(page)).toBeHidden();
});

test("an invite that the board did not confirm is checked before trying again", async ({
  page,
  pageErrors,
  signInBoard,
}) => {
  await openAccess(page, pageErrors, signInBoard);
  await fill(page, pageErrors, NEW);
  await expect(invite(page)).toBeEnabled();
  await page.route(`**${INVITES}`, async (route) => {
    if (route.request().method() !== "POST") {
      return route.fallback();
    }
    await route.fetch();
    return route.fulfill({ status: 503, json: { error: { code: "unavailable", message: "The board is busy." } } });
  });

  pageErrors.allow(503, INVITES);
  pageErrors.allow(404, PREVIEW);
  await invite(page).click();
  await expect(form(page).getByRole("alert")).toContainText("The board did not confirm the change.");
  await expect(row(page, NEW)).toBeVisible();
  await expect(already(page)).toBeVisible();
  await expect(invite(page)).toBeDisabled();

  await showButton(page, NEW).click();
  await expect(made(page, NEW).getByRole("textbox")).toHaveValue(new RegExp(`using ${NEW}`));
});

test("HTML in the provider's label stays text", async ({ page, pageErrors, signInBoard }) => {
  const label = "<img src=x onerror=alert(1)> Acme";
  await openAccess(page, pageErrors, signInBoard, { label });

  await fill(page, pageErrors, NEW);
  await expect(form(page)).toContainText(`they sign in with ${label},`);
  await invite(page).click();
  await expect(made(page, NEW).getByRole("textbox")).toHaveValue(new RegExp("<img src=x onerror=alert"));
  await expect(row(page, NEW)).toBeVisible();
  await expect(pane(page).locator("img")).toHaveCount(0);
});

test("an invite is made and cancelled with the keyboard, on a phone", async ({ page, pageErrors, signInBoard }) => {
  await openAccess(page, pageErrors, signInBoard, { grants: [["*", "people", "read"]] });
  await page.setViewportSize({ width: 375, height: 740 });
  const address = "a.rather.long.address.for.a.phone@example.com";
  const narrow = () => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
  const fits = () => pane(page).locator("#access-body").evaluate((body) => body.scrollWidth <= body.clientWidth);

  await fill(page, pageErrors, address, { preset: "Lead" });
  await expect(invite(page)).toBeEnabled();
  await invite(page).scrollIntoViewIfNeeded();
  await shot(page, "invite-phone-form");
  await who(page).press("Enter");
  await expect(made(page, address).getByRole("heading")).toBeFocused();
  expect(await narrow()).toBe(true);
  expect(await fits()).toBe(true);
  await shot(page, "invite-phone-message");

  await page.keyboard.press("Tab");
  await expect(made(page, address).getByRole("textbox")).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(made(page, address).getByRole("button", { name: "Done" })).toBeFocused();
  await page.keyboard.press("Enter");

  await cancelButton(page, address).press("Enter");
  await expect(question(page).getByRole("button", { name: "Keep it" })).toBeFocused();
  await question(page).scrollIntoViewIfNeeded();
  expect(await fits()).toBe(true);
  await shot(page, "invite-phone-cancel");
  await page.keyboard.press("Tab");
  await page.keyboard.press("Enter");
  await expect(said(page, "Invite cancelled.")).toBeVisible();
});

test("an open invite shows its message again, with the address where sign-in works", async ({
  page,
  pageErrors,
  signInBoard,
}) => {
  await page.route(`**${INVITES}`, async (route) => {
    if (route.request().method() !== "GET") {
      return route.fallback();
    }
    const response = await route.fetch();
    const json = await response.json();
    expect(json.url).toBe(signInBoard.url);
    return route.fulfill({ response, json: { ...json, url: "https://board.example" } });
  });
  await openAccess(page, pageErrors, signInBoard);
  await send(page, pageErrors, NEW);
  const message = made(page, NEW).getByRole("textbox", { name: "Message to send" });
  await expect(message).toHaveValue(new RegExp(`Open ${signInBoard.url} and choose`));

  await page.reload();
  await expect(made(page, NEW)).toHaveCount(0);
  await showButton(page, NEW).click();
  await expect(made(page, NEW).getByRole("heading")).toBeFocused();
  await expect(message).toHaveValue(/on Openboard\. Open https:\/\/board\.example and choose “Sign in with Okta”/);
  await made(page, NEW).getByRole("button", { name: "Done" }).click();
  await expect(showButton(page, NEW)).toBeFocused();
});

test("an invite answered after the view was left and reopened is listed", async ({ page, pageErrors, signInBoard }) => {
  await openAccess(page, pageErrors, signInBoard);
  await fill(page, pageErrors, NEW);
  const post = await hold(page, `**${INVITES}`, "POST");
  await invite(page).click();
  await post.held;

  await channels(page).getByRole("link", { name: "Tasks", exact: true }).click();
  const listed = page.waitForResponse((response) => response.url().endsWith(INVITES));
  await channels(page).getByRole("link", { name: "Access", exact: true }).click();
  await listed;
  await expect(openInvites(page)).toBeHidden();
  post.release();

  await expect(row(page, NEW)).toBeVisible();
  await expect(showButton(page, NEW)).toBeVisible();
});

test("a read of the invites that failed is tried again, and the last list stays meanwhile", async ({
  page,
  context,
  pageErrors,
  signInBoard,
}) => {
  await openAccess(page, pageErrors, signInBoard);
  await send(page, pageErrors, NEW);
  const other = await secondTab(context, page);
  await cancelInvite(other, NEW);
  await other.close();

  let answer;
  const gate = new Promise((resolve) => (answer = resolve));
  let reads = 0;
  await page.route(`**${INVITES}`, async (route) => {
    reads += 1;
    if (reads === 1) {
      pageErrors.allow(503, INVITES);
      return route.fulfill(busy);
    }
    await gate;
    return route.fallback();
  });
  await comeBack(page);

  await expect.poll(() => reads, { timeout: 15_000 }).toBe(2);
  await expect(row(page, NEW)).toBeVisible();
  await expect(made(page, NEW)).toBeVisible();
  answer();
  await expect(openInvites(page)).toBeHidden();
  await expect(made(page, NEW)).toHaveCount(0);
});

test("the message closes when its invite has been used", async ({ page, pageErrors, signInBoard, newVisitor }) => {
  await openAccess(page, pageErrors, signInBoard);
  await send(page, pageErrors, NEW);

  const visitor = await newVisitor();
  await signInBoard.standIn(visitor.context());
  signInBoard.signsInAs(NEW);
  pageErrors.allow(401, "/v1/web/session");
  await visitor.goto(signInBoard.url);
  await visitor.getByRole("button", { name: "Sign in with Okta" }).click();
  await expectLive(visitor);

  await comeBack(page);
  await expect(made(page, NEW)).toHaveCount(0);
});

test("focus that has moved on stays where it is after a cancel", async ({ page, pageErrors, signInBoard }) => {
  await openAccess(page, pageErrors, signInBoard);
  await send(page, pageErrors, NEW);
  const removal = await hold(page, `**${INVITES}/*`, "DELETE");
  await cancelButton(page, NEW).click();
  await question(page).getByRole("button", { name: "Yes, cancel invite" }).click();
  await removal.held;

  const elsewhere = pane(page).getByRole("combobox", { name: "Person or agent" });
  await elsewhere.focus();
  removal.release();
  await expect(said(page, "Invite cancelled.")).toBeVisible();
  await expect(elsewhere).toBeFocused();
});

test("too many requests is a refusal, not an unconfirmed change", async ({ page, pageErrors, signInBoard }) => {
  await openAccess(page, pageErrors, signInBoard);
  await fill(page, pageErrors, NEW);
  await expect(invite(page)).toBeEnabled();
  await page.route(`**${INVITES}`, (route) =>
    route.request().method() === "POST" ? route.fulfill(limited) : route.fallback(),
  );
  pageErrors.allow(429, INVITES);
  await invite(page).click();
  await expect(form(page).getByRole("alert")).toHaveText("Too many requests.retry after 60 seconds");
  await expect(form(page)).toContainText("You can invite them");
  await expect(invite(page)).toBeEnabled();

  await page.unroute(`**${INVITES}`);
  await invite(page).click();
  await expect(made(page, NEW)).toBeVisible();
  await page.route(`**${INVITES}/*`, (route) => {
    pageErrors.allow(429, new URL(route.request().url()).pathname);
    return route.fulfill(limited);
  });
  await cancelButton(page, NEW).click();
  await question(page).getByRole("button", { name: "Yes, cancel invite" }).click();
  await expect(question(page).getByRole("alert")).toHaveText("Too many requests.retry after 60 seconds");
  await expect(question(page).getByRole("button", { name: "Yes, cancel invite" })).toBeEnabled();
});

test("an offer that the board has withdrawn is not made again", async ({ page, pageErrors, signInBoard }) => {
  await openAccess(page, pageErrors, signInBoard);
  await fill(page, pageErrors, NEW);
  await expect(invite(page)).toBeEnabled();
  await page.route(`**${INVITES}`, (route) =>
    route.request().method() === "POST"
      ? route.fulfill({
          status: 403,
          json: { error: { code: "invites_off", message: "invites are not on for this board" } },
        })
      : route.fulfill({ json: { may_invite: false, invites: [] } }),
  );
  pageErrors.allow(403, INVITES);
  const listed = page.waitForResponse((response) => response.request().method() === "GET" && response.url().endsWith(INVITES));
  await invite(page).click();
  await listed;
  await expect(form(page).getByRole("alert")).toHaveText("invites are not on for this board");

  pageErrors.allow(404, PREVIEW);
  await form(page).getByRole("combobox", { name: "Channel" }).fill("docs");
  await expect(form(page).getByRole("alert")).toContainText("no agent or person is named");
  await expect(invite(page)).toHaveCount(0);
});

test("only a change of the end offers again without asking the board", async ({ page, pageErrors, signInBoard }) => {
  await openAccess(page, pageErrors, signInBoard);
  let previews = 0;
  page.on("request", (request) => (previews += request.url().endsWith(PREVIEW) ? 1 : 0));
  await fill(page, pageErrors, NEW);
  await expect(invite(page)).toBeEnabled();
  let asked = previews;

  await form(page).getByRole("combobox", { name: "Until" }).selectOption("7");
  await expect(form(page)).toContainText(/The access ends .+, counted from now, also if they sign in later\./);
  expect(previews).toBe(asked);

  pageErrors.allow(404, PREVIEW);
  await form(page).getByRole("combobox", { name: "Channel" }).fill("docs");
  await expect.poll(() => previews).toBe((asked += 1));
  await expect(invite(page)).toBeEnabled();
  pageErrors.allow(404, PREVIEW);
  await can(page).selectOption("Lead");
  await expect.poll(() => previews).toBe(asked + 1);
  await expect(form(page)).toContainText("They can make private channels and manage them.");
});

test("what the board refuses in a preview is not offered", async ({ page, pageErrors, signInBoard }) => {
  await openAccess(page, pageErrors, signInBoard, { manager: "read,grant.manage" });
  await fill(page, pageErrors, NEW, { preset: "Read only" });
  await expect(invite(page)).toBeEnabled();

  pageErrors.allow(403, PREVIEW);
  await can(page).selectOption("Take part");
  await expect(form(page).getByRole("alert")).toBeVisible();
  await expect(form(page)).not.toContainText("You can invite them");
  await expect(invite(page)).toHaveCount(0);

  pageErrors.allow(404, PREVIEW);
  await can(page).selectOption("Read only");
  await expect(invite(page)).toBeEnabled();
  pageErrors.allow(400, PREVIEW);
  await form(page).getByRole("combobox", { name: "Channel" }).fill("Not A Channel");
  await expect(form(page).getByRole("alert")).toBeVisible();
  await expect(form(page)).not.toContainText("You can invite them");
  await expect(invite(page)).toHaveCount(0);
});

test("a refusal for too many open invites gives way once the list changes", async ({
  page,
  pageErrors,
  signInBoard,
}) => {
  await openAccess(page, pageErrors, signInBoard);
  await send(page, pageErrors, NEW);
  await fill(page, pageErrors, "kim@example.com");
  await expect(invite(page)).toBeEnabled();
  await page.route(`**${INVITES}`, (route) =>
    route.request().method() === "POST"
      ? route.fulfill({ status: 409, json: { error: { code: "too_many_invites", message: "Too many open invites." } } })
      : route.fallback(),
  );
  pageErrors.allow(409, INVITES);
  await invite(page).click();
  await expect(form(page).getByRole("alert")).toHaveText("Too many open invites.");

  pageErrors.allow(404, PREVIEW);
  await cancelInvite(page, NEW);
  await expect(form(page).getByRole("alert")).toHaveCount(0);
  await expect(invite(page)).toBeEnabled();
});

test("saving a grant does not wait for the list of invites", async ({ page, pageErrors, signInBoard }) => {
  await openAccess(page, pageErrors, signInBoard);
  const list = await hold(page, `**${INVITES}`, "GET");
  await fill(page, pageErrors, ADA, { refused: false });
  await form(page).getByRole("button", { name: "Save", exact: true }).click();
  await list.held;

  const change = pane(page).getByRole("button", { name: `Change access for ${ADA}, team and everything under it` });
  await expect(change).toBeFocused();
  const elsewhere = pane(page).getByRole("combobox", { name: "Person or agent" });
  await elsewhere.focus();
  const listed = page.waitForResponse((response) => response.url().endsWith(INVITES));
  list.release();
  await listed;
  await expect(elsewhere).toBeFocused();
});

test("the All people grants listed are those that still count after the sign-in", async ({
  page,
  pageErrors,
  signInBoard,
  newVisitor,
}) => {
  await openAccess(page, pageErrors, signInBoard, {
    grants: [
      ["*", "people", "read,post"],
      ["docs/", "people", "read"],
      ["team/", "people", "read,label"],
      ["team/wiki", "people", "read,react"],
      ["team/secret/", "people", "none"],
      ["team/vault/", "everyone", "none"],
      ["team/open/", "everyone", "none"],
      ["team/open/", "people", "read"],
    ],
  });
  await fill(page, pageErrors, NEW, { preset: "Read only" });
  await expect(invite(page)).toBeEnabled();
  const listAfter = (title) =>
    form(page).locator(`p:text-is("${title}") + ul`).getByRole("listitem");
  await expect(listAfter("They also get what All people has elsewhere:")).toHaveText([
    "Whole board: Custom (read, post)",
    "docs and everything under it: Read only (read)",
  ]);
  await expect(listAfter("Nobody has access in:")).toHaveText(["team/vault and everything under it"]);
  await expect(listAfter("All people's access replaces this one in:")).toHaveText([
    "team/open and everything under it: Read only (read)",
    "team/secret and everything under it: No access",
    "team/wiki only: Custom (read, react)",
  ]);
  await invite(page).scrollIntoViewIfNeeded();
  await shot(page, "invite-all-people");
  await invite(page).click();
  await expect(made(page, NEW)).toBeVisible();

  const visitor = await newVisitor();
  await signInBoard.standIn(visitor.context());
  signInBoard.signsInAs(NEW);
  pageErrors.allow(401, "/v1/web/session");
  await visitor.goto(signInBoard.url);
  await visitor.getByRole("button", { name: "Sign in with Okta" }).click();
  await expectLive(visitor);

  const may = async (channel) => {
    const query = new URLSearchParams({ channel, for: NEW });
    const response = await page.request.get(`${signInBoard.url}/v1/boards/general/explain?${query}`);
    return (await response.json()).verbs;
  };
  expect(await may("team")).toBe("read");
  expect(await may("team/build")).toBe("read");
  expect(await may("team/wiki")).toBe("read,react");
  expect(await may("team/secret/x")).toBe("none");
  expect(await may("team/vault/x")).toBe("none");
  expect(await may("team/open/x")).toBe("read");
  expect(await may("docs/guide")).toBe("read");
  expect(await may("other")).toBe("read,post");
});
