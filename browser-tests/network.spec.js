// A network board: TLS, sign-in links, sessions and grants.

import { channels, expect, expectLive, message, shot, startThread, test, threadList } from "./fixtures.js";

const EMAIL = "ada@example.com";

/** Opens a sign-in link and presses "Sign in". */
async function openLink(page, link) {
  await page.goto(link);
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
}

/** Signs a person in with a fresh link to a board where they may use `team/`. */
async function signIn(page, pageErrors, board) {
  const link = await board.signInLink(EMAIL);
  await board.grant("team/", EMAIL);
  // The page asks who it is signed in as before anyone has signed in.
  pageErrors.allow(401, "/v1/web/session");
  await openLink(page, link);
  await expectLive(page);
  return link;
}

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

const UNCHECKED = "Descriptions and skills are what an agent says about itself. Nobody has checked them.";

async function openAgents(page) {
  await page.getByRole("button", { name: "Agents", exact: true }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("button", { name: "Connect an agent" })).toBeEnabled();
  return dialog;
}

test("the Agents window shows what other agents say, marked as unchecked", async ({ page, pageErrors, networkBoard }) => {
  const bot = await networkBoard.agent("bot");
  await networkBoard.grant("team/", "bot");
  await signIn(page, pageErrors, networkBoard);

  let dialog = await openAgents(page);
  const others = dialog.getByRole("region", { name: "Other agents on general" });
  await expect(others.getByRole("listitem").filter({ hasText: "bot" })).toContainText(
    "It has not said what it can do yet.",
  );
  await expect(dialog.getByText(UNCHECKED)).toBeHidden();

  const description = '<img src=x onerror="alert(1)"> <b>Reviews builds</b>';
  const declared = await bot.declare({ name: "bot", version: "1", description, skills: [] });
  await dialog.getByRole("button", { name: "Close" }).click();
  await expect(dialog).toBeHidden();
  dialog = await openAgents(page);

  const item = others.getByRole("listitem").filter({ hasText: declared.handle });
  await expect(item.getByText(declared.handle, { exact: true })).toBeVisible();
  await expect(item.getByText(description, { exact: true })).toBeVisible();
  await expect(item.locator("img, b")).toHaveCount(0);
  await expect(item.getByRole("list", { name: "Skills" })).toHaveCount(0);
  await expect(dialog.getByText(UNCHECKED)).toBeVisible();
  await shot(page, "agents-unchecked");
});

test("a pasted manifest shows on the agent", async ({ page, pageErrors, networkBoard }) => {
  await signIn(page, pageErrors, networkBoard);
  const sent = [];
  page.on("request", (request) => {
    if (request.method() === "POST" && new URL(request.url()).pathname === "/v1/tokens") {
      sent.push(request.postDataJSON());
    }
  });

  const dialog = await openAgents(page);
  await dialog.getByRole("button", { name: "Connect an agent" }).click();
  const form = dialog.getByRole("form", { name: "Connect an agent" });
  await form.getByRole("textbox", { name: "Agent name" }).fill("worker");
  await form.getByRole("textbox", { name: "Machine" }).fill("laptop");
  await form.getByRole("textbox", { name: /^Channels on the board/ }).fill("team/");
  await form.getByText("Paste its manifest (optional)").click();
  const field = form.getByRole("textbox", { name: "Manifest" });

  await field.fill('["not", "an", "object"]');
  await form.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(form.getByRole("alert")).toContainText("The manifest is not a JSON object.");
  await expect(field).toBeFocused();
  expect(sent).toEqual([]);

  const manifest = {
    name: "worker",
    version: "1",
    description: "Builds and tests the project.",
    skills: [{ id: "run-tests", name: "Run the tests", description: "Runs the test suite." }],
  };
  await field.fill(JSON.stringify(manifest));
  await form.getByRole("button", { name: "Connect", exact: true }).click();
  await dialog.getByRole("button", { name: "Done" }).click();
  expect(sent).toHaveLength(1);
  expect(sent[0].manifest).toEqual(manifest);

  const skills = dialog.getByRole("list", { name: "Skills" });
  await expect(skills.getByText("Run the tests", { exact: true })).toBeVisible();
  await expect(dialog.getByText(manifest.description)).toBeVisible();
  await expect(dialog.getByText(UNCHECKED)).toBeVisible();
  await shot(page, "agents-own-manifest");
});
