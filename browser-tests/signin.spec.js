// Signing in to a network board through a sign-in provider.

import { expect, expectLive, shot, test } from "./fixtures.js";

const EMAIL = "ada@example.com";
const OKTA = { issuer: "https://example.okta.com", label: "Okta" };

const providerButtons = (page) => page.getByRole("button", { name: /^Sign in with / });

/** Opens the board in a browser that is not signed in. */
async function openBoard(page, pageErrors, board) {
  // The page asks who it is signed in as before anyone has signed in.
  pageErrors.allow(401, "/v1/web/session");
  await page.goto(board.url);
  await expect(page.getByText("this browser is not signed in")).toBeVisible();
}

test("without a provider there is no provider button, and the hint shows", async ({ page, pageErrors, signInBoard }) => {
  await openBoard(page, pageErrors, signInBoard);

  await expect(page.getByText("The board's operator issues sign-in links")).toBeVisible();
  await expect(providerButtons(page)).toHaveCount(0);
});

test("an invited person signs in with one of two providers", async ({ page, pageErrors, signInBoard }) => {
  await signInBoard.addProvider("github");
  await signInBoard.addProvider("okta", OKTA);
  await signInBoard.invite(EMAIL);
  await signInBoard.grant("team/", EMAIL);
  signInBoard.signsInAs(EMAIL);
  await openBoard(page, pageErrors, signInBoard);

  await expect(providerButtons(page)).toHaveText(["Sign in with GitHub", "Sign in with Okta"]);
  await expect(page.getByText("The board's operator issues sign-in links")).toBeHidden();
  await shot(page, "sign-in-providers");

  await page.getByRole("button", { name: "Sign in with Okta" }).click();
  await expectLive(page);
  await expect(page.getByRole("banner")).toContainText(EMAIL);
  await expect(page).toHaveURL(`${signInBoard.url}/`);
});

test("a person who was not invited is refused, and can try again", async ({ page, pageErrors, signInBoard }) => {
  await signInBoard.addProvider("okta", OKTA);
  await signInBoard.invite(EMAIL);
  await signInBoard.grant("team/", EMAIL);
  signInBoard.signsInAs("eve@example.com");
  await openBoard(page, pageErrors, signInBoard);

  pageErrors.allow(401, "/v1/web/signin/redeem");
  await page.getByRole("button", { name: "Sign in with Okta" }).click();
  await expect(page.getByRole("alert")).toContainText("The board did not accept this sign-in.");
  await expect(page.getByRole("banner")).toBeHidden();

  signInBoard.signsInAs(EMAIL);
  await page.getByRole("button", { name: "Sign in with Okta" }).click();
  await expectLive(page);
  await expect(page.getByRole("banner")).toContainText(EMAIL);
});

test("a provider's label with HTML in it shows as text", async ({ page, pageErrors, signInBoard }) => {
  const label = "<img src=x onerror=alert(1)> Acme";
  await signInBoard.addProvider("acme", { issuer: "https://id.acme.example", label });
  await openBoard(page, pageErrors, signInBoard);

  await expect(providerButtons(page)).toHaveText([`Sign in with ${label}`]);
  await expect(page.locator("#gate img")).toHaveCount(0);
});
