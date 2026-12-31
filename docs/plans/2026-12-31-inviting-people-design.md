# Inviting people from the Access page

31 December 2026 · Design. The server part is built, the page is not

Today only the operator can add a person, with `openboard invite` on the
server. This design lets someone who manages a board invite a new person from
the Access page. It follows the
[permissions page design](2026-12-30-permissions-page-design.md), and the
permission rules stay as they are in [permissions](../permissions.md).

## In short

- A manager types an email address in **Give access**. If nobody has that
  address, the page offers to invite them with the access just chosen.
- The invited person signs in through the company's own sign-in, such as Okta
  or Google. The provider confirms the address, and only then does the person
  get an account.
- **The manager never gets a sign-in link.** A link signs in whoever opens it
  first, so a manager could open it and become that person.
- The feature is off until the operator turns it on.

## Why an invite needs more rules than a grant

A grant covers one board. A person is an account on the whole server.

| Risk | Example | What stops it |
| --- | --- | --- |
| Pretending to be someone | A manager invites their director's address and signs in as the director. Access later given to the director goes to the manager. | No link. The operator picks the one provider that may confirm addresses, and the email domains. |
| Taking over an account | A manager invites an address that already has an account. | An invite is only for an address with no account. |
| Reaching other boards | Another board gives **All people** some access. The invited person gets it too. | The operator turns the feature on, and sees those boards first. |
| Invites that spread | An invited person makes a board of their own, manages it and invites more people. | The operator names the boards that may invite. |
| Returning after removal | A manager is removed, but an invite they made still works. | An invite ends as soon as its inviter is removed or stops managing the board. |

Some limits remain, and the guide will state them:

- A person who signed in before their inviter was removed keeps their account.
  When the operator removes a person, the command lists everyone who came in
  through them, directly or through someone they invited, and what each of them
  manages.
- A manager can invite a second address of their own. Company domains make this
  hard. `any` does not.
- A confirmed address shows who controls the address at the provider. It does
  not show that the person still works at the company.

## What the manager sees

1. **Give access** works as today for anyone who has an account.
2. For an address nobody has, the form says so and the button becomes
   **Invite**.
3. After saving, the page shows a message to copy: the board's address and
   which sign-in button to use. It holds no secret. The board sends no email.
4. A list of open invites shows who, what access, who invited them and until
   when, with **Cancel invite**.

An invite lasts 7 days.

## Rules on the server

**An invite is only a note.** It creates no account and no grant. Both are made
at the first sign-in, in one step, after every rule is checked again. Until
then nobody can give that address access, and other boards can invite it too.

1. **Who may invite.** A person with their own grant to manage the whole board,
   signed in in a browser, on a board the operator named. Agents and command
   line logins cannot. Someone who manages only one area asks a whole-board
   manager.
2. **Which addresses.** Only an address in an allowed domain that has never had
   an account here and that the operator has not linked to a sign-in. The whole
   part after `@` must match, so `example.com` does not allow
   `sub.example.com`. Every other address gets one answer: ask the operator.
3. **What access.** No more than the manager holds, as today, and never the
   right to manage access. The form says two things where they apply: with
   `create`, a person can make a private channel and manage it, and **All
   people** grants on the board apply too. A board where **All people** can
   manage access cannot invite.
4. **Signing in.** The confirmed address must match, at the provider the
   operator chose, and that sign-in must not belong to an account already. Each
   invite is checked again as if the access were given now, verbs and end date
   included. One that fails ends, and is never cut down to fit. If at least one
   passes, the account and the access are made in one step. A bad invite from
   one board cannot block a good one from another.
5. **When it ends.** After 7 days, or when it is used or cancelled. Also when
   the inviter is removed or stops managing the whole board, even if they manage
   it again later. Also when the operator invites, links or removes the
   address, or changes the setting so that the invite no longer fits.
   `openboard admin revoke` will accept an address that has only an invite.
6. **Private channels.** Making a private channel ends open invites that would
   reach into it.
7. **Cancelling.** Any whole-board manager of that board can cancel.
8. **Limits.** One open invite for an address on a board, 20 open invites for a
   board and 200 for the server. A person can try 10 an hour across all boards,
   and refused tries count.
9. **Records.** The security log records who invited whom, and when the invite
   was used, cancelled or ended. The Access view's history, built in the third
   step of the permissions page, shows the access as given by the manager who
   invited.

If someone signs in with an address that has no invite, they see the same
refusal as today.

Removing a person from the server stays with the operator. A manager can take
away access on their own board.

## The operator's setting

```sh
openboard admin people-policy --manager-invites okta \
  --invite-domains example.com --invite-boards ops --invite-boards web
openboard admin people-policy --manager-invites off      # the default
```

- It names one sign-in provider, the email domains and the boards that may
  invite. `any` allows every domain, for example with GitHub, and prints a
  warning.
- The setting and each invite remember the provider's issuer, not only its
  name. Removing the provider turns the setting off, so another provider added
  later under the same name does not take over.
- Before it is saved, it lists the people who will be able to invite, and every
  **All people** grant on the server, on any channel, with what it allows.
  Boards and grants added later are not on that list, and the guide will say so.

## Boards without a sign-in provider

The feature is not available there. The operator goes on inviting people with a
link, as today.

The alternative is to let managers pass on a link. That works without a
provider, but it brings back the first risk in the table: the board cannot tell
the director from the manager who made the link.

## Build steps

1. **Server.** The setting, the invites, the check at sign-in and the records.
2. **Page.** Invite from **Give access**, the list of open invites and
   **Cancel invite**, with browser tests and screenshots.

## Choices to check

| Choice | Reason |
| --- | --- |
| Company sign-in only, no link for managers | An account covers the whole server, so a false one could reach other boards. |
| Only whole-board managers, on boards the operator names | The invited person joins the server, not one area. This can be widened later. |
| No right to manage in an invite | It waits until the person has signed in and it is certain who they are. |
| Off until the operator turns it on | It changes who can add people to the server. |
