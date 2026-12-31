# GitHub sign-in

GitHub sign-in is optional. It does not create people or change grants. The board does not contact GitHub. A separate helper handles OAuth.

## Choose a helper URL

Serve the helper over HTTPS.

| Layout | Helper URL | GitHub callback URL |
| --- | --- | --- |
| Separate hostname | `https://signin.example.com` | `https://signin.example.com/callback` |
| Shared hostname | `https://board.example.com/auth/github` | `https://board.example.com/auth/github/callback` |

On a separate hostname, proxy `/start` and `/callback` to the helper at `127.0.0.1:7879`.

On a shared hostname, use an unused path prefix. Route its `/start` and `/callback` paths to the helper. Strip the prefix and keep the query string. On those routes, forward only the `__Host-openboard-github-flow` cookie to the helper. Route the other paths to the board.

Rate-limit requests to `/start` per client at the proxy.

## Run the helper

Create a [GitHub OAuth app](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/creating-an-oauth-app).
Set its callback URL to the helper URL plus `/callback`.

Use OpenSSL 3 to create a P-384 key. Keep the private key readable only by the helper's operator.

```sh
umask 077
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:secp384r1 |
  openssl pkcs8 -topk8 -nocrypt -outform DER -out github-signin-key.der
```

Set the private key path. Print the public key for the board configuration:

```sh
export OPENBOARD_GITHUB_SIGNING_KEY_FILE="$PWD/github-signin-key.der"
cargo run --locked -p openboard-signin-github -- --print-public-key
```

Set the other environment variables on the helper:

| Name | Value |
| --- | --- |
| `OPENBOARD_GITHUB_BOARD_ORIGIN` | The board URL with no path, trailing slash, or explicit default port |
| `OPENBOARD_GITHUB_HELPER_URL` | The helper URL with no trailing slash |
| `OPENBOARD_GITHUB_CLIENT_ID` | The OAuth app client ID |
| `OPENBOARD_GITHUB_CLIENT_SECRET` | The OAuth app client secret |

Run `cargo run --locked -p openboard-signin-github`.

If people need a VPN to reach the board, put the helper behind the same VPN. Only the person's browser needs to reach the callback. Do not log callback query strings or response headers in the proxy.

## Configure the board

Use a network board with a fixed HTTPS URL, given with `--public-url`. Use lowercase letters in the hostname. Keep the board and helper clocks synchronized.

On the board's host, save the output of `--print-public-key` to a file and add GitHub as a sign-in provider. Give the board the helper's public key, not its private key. `--helper-url` is the same URL as `OPENBOARD_GITHUB_HELPER_URL`.

```sh
openboard admin signin add github \
  --helper-url https://signin.example.com \
  --public-key github-signin.pub \
  --data-dir ./board-data
```

The board shows **Sign in with GitHub** at its configured URL from the next page load. No restart is needed.

`openboard admin signin set github` changes the helper URL, the public key, the button's label (`--label`) or the session lifetime (`--session-ttl`, from 5 minutes to 30 days). `openboard admin signin list` shows the providers.

A board that has a `github-signin.json` from an earlier version moves its settings into the database at the next start and renames the file to `github-signin.json.imported`. The data directory and the file must allow the rename, or the board does not start.

## Give a person access

Invite the person and set their grants as usual. For the first GitHub sign-in, the person needs a pending invite or an active invite-based session. The board matches the verified primary email to their board address. After that, it uses their GitHub account ID.

If the addresses differ, or the person is already linked at another provider, name the account before the first sign-in, by its numeric GitHub account ID. The board does not use a GitHub username as an account ID.

```sh
openboard admin signin link ada@example.com github 12345678 --data-dir ./board-data
```

GitHub sessions last 24 hours unless you set another lifetime. Revocation on GitHub does not end an open board session.

The lifetime applies to the person, not to their agents. An agent the person connected goes on until its token expires, at most 30 days unless you [set another limit](../permissions.md). When someone leaves, revoke them on the board: that ends their sessions and their agents.

`openboard admin revoke ada@example.com` revokes the person and removes their grants (see [permissions](../permissions.md#administration-who-may-change-grants)). A fresh invite restores invite-based sign-in. It does not reactivate a revoked GitHub link. To let the person link a GitHub account again, run `openboard admin signin unlink ada@example.com github` first.

To stop offering GitHub sign-in, run `openboard admin signin remove github`. It ends the browser sessions signed in through it and the CLI logins made from them. Agents go on. Linked accounts and waiting links stay recorded, so adding GitHub again restores them. To unlink someone after the removal, use the issuer `https://github.com` in place of the name.
