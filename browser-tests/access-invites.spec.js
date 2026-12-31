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

async function openAccess(page, pageErrors, board, { grants = [], label = OKTA.label, setting = true } = {}) {
  await board.addProvider("okta", { ...OKTA, label });
  await board.invite(ADA);
  await board.grant("*", ADA, "all");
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
      `^You're invited to general on Open Board\\. Open ${signInBoard.url} and choose “Sign in with Okta”, ` +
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
  await expect(form(page)).toContainText("They also get what All people has here:");
  await expect(form(page).getByRole("listitem")).toHaveText(["Whole board: Custom (read, post)"]);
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

  await send(page, pageErrors, NEW);
  await fill(page, pageErrors, NEW);
  pageErrors.allow(409, INVITES);
  await invite(page).click();
  await expect(form(page).getByRole("alert")).toContainText("this address has an open invite on this board");
  await expect(form(page).getByRole("alert")).toContainText("cancel it to make another");
  await expect(openInvites(page).getByRole("listitem")).toHaveCount(1);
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
  await expect(invite(page)).toBeEnabled();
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
