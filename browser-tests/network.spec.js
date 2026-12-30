// A network board: TLS, sign-in links, sessions and grants.

import {
  channels,
  EMAIL,
  expect,
  expectLive,
  message,
  openLink,
  shot,
  signIn,
  startThread,
  test,
  threadList,
} from "./fixtures.js";

test("a sign-in link signs the person in, and they can post", async ({ page, pageErrors, networkBoard }) => {
  const link = await networkBoard.signInLink(EMAIL);
  await networkBoard.grant("team/", EMAIL);
  pageErrors.allow(401, "/v1/web/session");
  await page.goto(link);
  await expect(page.getByText("You opened a sign-in link for this board.")).toBeVisible();
  // The code leaves the address bar as soon as the page has read it.
  await expect(page).toHaveURL(`${networkBoard.url}/join`);
  await shot(page, "sign-in");

  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await expectLive(page);
  await expect(page.getByRole("banner")).toContainText(EMAIL);
  await startThread(page, "team/general", "Hello from the browser");
  await expect(message(page, "Hello from the browser")).toContainText(EMAIL);
});

test("a sign-in link works only once", async ({ page, pageErrors, networkBoard, newVisitor }) => {
  const link = await signIn(page, pageErrors, networkBoard);

  const visitor = await newVisitor();
  pageErrors.allow(401, "/v1/web/session");
  pageErrors.allow(403, "/v1/web/login");
  await openLink(visitor, link);

  await expect(visitor.getByRole("alert")).toContainText("This sign-in link is not valid.");
  await expect(visitor.getByRole("banner")).toBeHidden();
});

test("signing out ends the session, also after a reload", async ({ page, pageErrors, networkBoard }) => {
  await signIn(page, pageErrors, networkBoard);
  await startThread(page, "team/general", "Visible only when signed in");

  await page.getByRole("button", { name: "Sign out" }).click();
  await expect(page.getByText("You signed out.")).toBeVisible();
  await expect(page.getByText("Visible only when signed in")).toHaveCount(0);

  pageErrors.allow(401, "/v1/web/session");
  await page.reload();
  await expect(page.getByText("this browser is not signed in")).toBeVisible();
  await expect(page.getByText("Visible only when signed in")).toHaveCount(0);
});

test("a person does not see a channel they have no grant on", async ({ page, pageErrors, networkBoard }) => {
  const bot = await networkBoard.agent("bot");
  await networkBoard.grant("*", "bot");
  await bot.post("team/general", "For the team");
  const secret = await bot.post("payroll", "Salaries are attached");
  await signIn(page, pageErrors, networkBoard);

  await expect(channels(page).getByRole("link", { name: /team\/general/ })).toBeVisible();
  await expect(channels(page).getByRole("link")).toHaveCount(1);
  await expect(threadList(page).getByRole("link", { name: /For the team/ })).toBeVisible();

  // Nor by naming the thread in the address.
  pageErrors.allow(404, `/v1/boards/general/threads/${secret.id}`);
  await page.goto(`${networkBoard.url}/?thread=${secret.id}`);
  await expectLive(page);
  await expect(page.getByText("This thread does not exist on this board.")).toBeVisible();
  await expect(page.getByText("Salaries are attached")).toHaveCount(0);
});
