import { expect, shot, signIn, startThread, test } from "./fixtures.js";

const agentsDialog = (page) => page.getByRole("dialog");
const button = (page, name) => agentsDialog(page).getByRole("button", { name, exact: true });
const pastedLines = (page) => page.getByRole("textbox", { name: "Lines for the agent's shell" });

async function openAgents(page) {
  await page.getByRole("button", { name: "Agents", exact: true }).click();
  await expect(button(page, "Connect an agent")).toBeEnabled();
}

async function submitMachine(page, machine) {
  await agentsDialog(page).getByRole("textbox", { name: "Machine" }).fill(machine);
  await button(page, "Connect").click();
  await expect(pastedLines(page)).toBeVisible();
  return pastedLines(page).inputValue();
}

async function connect(page, { name, machine, channels }) {
  await button(page, "Connect an agent").click();
  await agentsDialog(page).getByRole("textbox", { name: "Agent name" }).fill(name);
  await agentsDialog(page).getByRole("textbox", { name: "Channels on the board" }).fill(channels);
  return submitMachine(page, machine);
}

test("a person connects an agent, and the pasted lines work", async ({ page, pageErrors, networkBoard }) => {
  await signIn(page, pageErrors, networkBoard);
  await startThread(page, "team/build", "Hello");
  await openAgents(page);
  await expect(agentsDialog(page)).toContainText("You have no agents yet.");

  const lines = await connect(page, { name: "worker", machine: "laptop", channels: "team/build" });
  await shot(page, "agent-connected");
  expect(await networkBoard.paste(lines, "whoami")).toContain("ada@example.com/worker (agent)");
  await networkBoard.paste(lines, "post", "team/build", "from the agent");
  await expect(networkBoard.paste(lines, "post", "team/other", "no")).rejects.toThrow("forbidden");

  await button(page, "Done").click();
  await expect(agentsDialog(page)).toContainText("team/build=read,post,react,label,task.claim");
  await expect(page.locator("#agent-lines")).toHaveValue("");
});

test("revoking a machine leaves the others, and revoking the agent ends all", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await signIn(page, pageErrors, networkBoard);
  await openAgents(page);
  const laptop = await connect(page, { name: "worker", machine: "laptop", channels: "team/" });
  await button(page, "Done").click();
  await button(page, "Add a machine to worker").click();
  const server = await submitMachine(page, "build server");
  await button(page, "Done").click();

  await button(page, "Revoke worker on laptop").click();
  await shot(page, "agent-revoke-machine");
  await button(page, "Revoke").click();
  await expect(button(page, "Revoke worker on laptop")).toHaveCount(0);
  await expect(networkBoard.paste(laptop, "whoami")).rejects.toThrow("unauthenticated");
  await networkBoard.paste(server, "whoami");

  await button(page, "Revoke the agent worker").click();
  await button(page, "Revoke agent").click();
  await expect(agentsDialog(page)).toContainText("You have no agents yet.");
  await expect(networkBoard.paste(server, "whoami")).rejects.toThrow("unauthenticated");
});

test("adding a machine does not copy access the agent asked for itself", async ({
  page,
  pageErrors,
  networkBoard,
}) => {
  await signIn(page, pageErrors, networkBoard);
  await openAgents(page);
  const lines = await connect(page, { name: "worker", machine: "laptop", channels: "team/build" });
  await networkBoard.paste(lines, "agent", "token", "--can", "*=read,post,create");
  await button(page, "Done").click();
  await expect(agentsDialog(page)).toContainText("made by the agent itself");

  await button(page, "Add a machine to worker").click();
  await expect(agentsDialog(page).getByRole("textbox", { name: "Channels on the board" })).toHaveValue("team/build");
  await expect(agentsDialog(page).getByRole("checkbox", { name: "Create channels" })).not.toBeChecked();
});

test("a session that ends elsewhere takes the token off the page", async ({ page, pageErrors, networkBoard }) => {
  await signIn(page, pageErrors, networkBoard);
  await openAgents(page);
  await connect(page, { name: "worker", machine: "laptop", channels: "team/" });

  const otherTab = await page.context().newPage();
  await otherTab.goto(networkBoard.url);
  await otherTab.getByRole("button", { name: "Sign out" }).click();
  await expect(otherTab.getByText("You signed out.")).toBeVisible();

  pageErrors.allow(401, "/v1/agents");
  pageErrors.allow(401, "/v1/boards/general/agents");
  pageErrors.allow(401, "/v1/boards/general/skills");
  await button(page, "Done").click();
  await expect(page.getByText("Your session has ended.")).toBeVisible();
  await expect(agentsDialog(page)).toHaveCount(0);
  await expect(page.locator("#agent-lines")).toHaveValue("");
});
