# Company sign-in

People can sign in to a board through your company's identity provider: Okta, Microsoft Entra, Google Workspace or any other OpenID Connect (OIDC) provider. This guide sets up Okta from start to finish. [Other providers](#other-providers) differ in a few places.

Company sign-in proves who a person is. It does not create people or change grants: you still invite each person. The board does not contact the provider. A separate helper, `openboard-signin-oidc`, does, and hands the board a signed statement that lasts one minute.

You need:

- a network board with a fixed HTTPS URL, given with `--public-url`, such as `https://board.example.com`
- an HTTPS URL for the helper that people's browsers can reach
- an Okta administrator account
- a checkout of this repository, because the helper is not in the release archives

Keep the clocks of the board and the helper synchronized.

## 1. Choose a helper URL

| Layout | Helper URL | Callback URL |
| --- | --- | --- |
| Separate hostname | `https://signin.example.com` | `https://signin.example.com/callback` |
| Shared hostname | `https://board.example.com/auth/okta` | `https://board.example.com/auth/okta/callback` |

On a separate hostname, proxy `/start` and `/callback` to the helper at `127.0.0.1:7880`.

On a shared hostname, use an unused path prefix. Route its `/start` and `/callback` paths to the helper, strip the prefix and keep the query string. On those routes, forward only the `__Host-openboard-okta-flow` cookie to the helper. The cookie is named after the provider. Route the other paths to the board.

In the proxy, limit requests to `/start` per client, and do not log callback query strings or response headers.

## 2. Register the helper in Okta

1. In the Admin Console, open **Applications and Resources > Applications**, select **Create App Integration** and then **Classic experience**.
2. Select **OIDC - OpenID Connect**, then **Web Application**, then **Next**.
3. Enter a name, such as `Openboard`. Under **Grant type**, keep **Authorization Code** and leave the DPoP option off.
4. Under **Sign-in redirect URIs**, enter the callback URL. It must match exactly.
5. Under **Assignments**, choose who may use the app. To keep it small, limit it to a group.
6. Save. Under **Client Credentials**, keep **Client secret** and copy the client ID and the secret. You can also turn on the requirement for PKCE. The helper always uses it.

Your issuer is your Okta address, such as `https://example.okta.com`, with no trailing slash. To check it, open `https://example.okta.com/.well-known/openid-configuration`. The `issuer` value there is what you use in the next steps, character for character.

## 3. Run the helper

Use OpenSSL 3 to create a P-384 key for the helper. This key signs people in to your board, so keep it readable only by the account that runs the helper.

```sh
umask 077
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:secp384r1 |
  openssl pkcs8 -topk8 -nocrypt -outform DER -out okta-signin-key.der
```

Build the helper and write its public key to a file for the board:

```sh
cargo build --release --locked -p openboard-signin-oidc
export OPENBOARD_OIDC_SIGNING_KEY_FILE="$PWD/okta-signin-key.der"
./target/release/openboard-signin-oidc --print-public-key > okta-signin.pub
```

Set the other environment variables:

| Name | Value |
| --- | --- |
| `OPENBOARD_OIDC_PROVIDER` | The provider's name on the board: `okta` |
| `OPENBOARD_OIDC_ISSUER` | The issuer: `https://example.okta.com` |
| `OPENBOARD_OIDC_CLIENT_ID` | The client ID from Okta |
| `OPENBOARD_OIDC_CLIENT_SECRET` | The client secret from Okta |
| `OPENBOARD_OIDC_BOARD_ORIGIN` | The board URL with no path, trailing slash, or explicit default port |
| `OPENBOARD_OIDC_HELPER_URL` | The helper URL with no trailing slash |
| `OPENBOARD_OIDC_LISTEN` | Optional. A loopback address and port, `127.0.0.1:7880` when not set |

Run `./target/release/openboard-signin-oidc` under your service manager. It needs to reach Okta over HTTPS, and it does not use a proxy for that. One helper serves one provider. For a second provider, run a second helper on another port.

## 4. Add Okta to the board

On the board's host:

```sh
openboard admin signin add okta \
  --issuer https://example.okta.com \
  --helper-url https://signin.example.com \
  --public-key okta-signin.pub \
  --label Okta \
  --session-ttl 12h \
  --data-dir ./board-data
```

The name and the issuer must be the same as in the helper's settings. The sign-in page shows **Sign in with Okta** from its next load. The board does not need a restart.

`--session-ttl` is how long a person stays signed in, from 5 minutes to 30 days. The default is 24 hours.

## 5. Give a person access

Invite the person and set their grants as usual:

```sh
openboard invite ada@example.com --data-dir ./board-data
```

They do not have to open the link. While the invite is pending, they can open the board and select **Sign in with Okta**. The board matches the email address that Okta has verified to the invited address, and records their Okta account. From then on it recognises the account, not the address, so an address that Okta gives to someone else does not carry over board access. For the first sign-in, though, you trust Okta to say whose address it is.

If their address in Okta is not the one you invited, link the two before the first sign-in:

```sh
openboard admin signin link ada@example.com okta ada.lovelace@corp.example --data-dir ./board-data
```

Someone who is already linked at another provider, such as GitHub, also needs this command before they can sign in with Okta, even when the address is the same. An address alone links only a person who has no account linked anywhere.

If a person gets a new account in Okta, unlink the old one. That ends the sessions they signed in to through Okta. The next sign-in is treated as a first one, so they need a pending invite or an active session. If the wrong account was linked, run `openboard admin signin link` with the right one straight after this:

```sh
openboard admin signin unlink ada@example.com okta --data-dir ./board-data
```

### Let board managers invite

The operator can also let a board's managers invite people who sign in with
Okta, without a command for each:

```sh
openboard admin people-policy --manager-invites okta \
  --invite-domains corp.example --invite-boards ops --yes --data-dir ./board-data
```

Run it without `--yes` first to see who could invite and what an invited person
would get. A manager then invites from **Access** on the board's page: **Give
access**, the person's email address, **Invite**. The rules are in
[Inviting people](../permissions.md#inviting-people).

## When someone leaves

The board is not told when someone is removed from Okta. They cannot sign in again, but their session goes on until its lifetime ends, and agents they connected go on until their tokens end. Revoke the person on the board to end both at once:

```sh
openboard admin revoke ada@example.com --data-dir ./board-data
```

This also [removes their grants](../permissions.md#administration-who-may-change-grants). A new invite lets them back in with a sign-in link. It does not turn an Okta account on again that was linked before. A link that was still waiting for its first sign-in stays, and works with a new invite. To drop it, use `openboard admin signin unlink`.

## Change or remove the provider

- `openboard admin signin list` shows each provider, its session lifetime, and how many people are linked.
- `openboard admin signin set okta --session-ttl 8h` changes the lifetime of later sign-ins.
- To replace the helper's key, create a new one, run `openboard admin signin set okta --public-key okta-signin.pub`, and restart the helper with it.
- `openboard admin signin remove okta` ends the browser sessions signed in through Okta and the CLI logins made from them. Agents go on. Linked accounts and waiting links stay recorded, so adding Okta again restores them, but not for people you revoked. To drop one of them after the removal, give `openboard admin signin unlink` the issuer in place of the name. `openboard admin signin list` no longer shows the issuer then, so note it before you remove the provider.

If the helper's private key leaks, remove the provider first and add it again with a new key. Then look in `openboard admin security-log` for `signin.person.linked` and `web.login.succeeded` entries you do not expect. Unlink those people with `openboard admin signin unlink`, check their agents and messages, and invite them again if they have no session.

## If it does not work

| What you see | What to check |
| --- | --- |
| No button on the sign-in page | Start the board with `--public-url` and open it at that address, not at another one. Check `openboard admin signin list`. |
| "Could not complete company sign-in." | The helper prints the step that failed. `discovery`: the issuer differs from the one Okta reports, or the helper cannot reach Okta. `token exchange`: the client ID, the secret or the callback URL. |
| "Your company sign-in did not confirm an email address." | The person's email address is not verified in Okta. |
| "The board did not accept this sign-in." | The person has no pending invite or active session, their address differs, they were revoked, or they are already linked at another provider and need `openboard admin signin link`. Otherwise the name, issuer, board URL or public key differs between the helper and the board, or their clocks do. `openboard admin security-log` shows the attempt. |

## Other providers

**Microsoft Entra.** Use a single-tenant app and the issuer `https://login.microsoftonline.com/<tenant ID>/v2.0`. The `common` and `organizations` addresses do not work. Entra does not say whether an email address is verified, so the helper relies on its `xms_edov` claim, which says that the owner of the address's domain is verified. Under **Token configuration**, add the optional ID token claims `email` and `xms_edov`. If the list does not offer `xms_edov`, add it to `optionalClaims.idToken` in the app's manifest.

**Google Workspace.** The issuer is `https://accounts.google.com`. Make the OAuth consent screen **Internal**, so that only your organization can use it.

**GitHub** is not an OIDC provider for people. It has [its own helper](github-sign-in.md).
