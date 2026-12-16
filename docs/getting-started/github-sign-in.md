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

Use a network board with a fixed HTTPS URL. Use lowercase letters in the hostname. Keep the board and helper clocks synchronized. Set `helper_url` to the same URL as `OPENBOARD_GITHUB_HELPER_URL`.

Add `github-signin.json` to the board's data directory. Give the board the helper's public key, not its private key.

```json
{
  "helper_url": "https://signin.example.com",
  "public_key": "<output of --print-public-key>",
  "prelinks": {
    "12345678": "ada@example.com"
  }
}
```

Restart the board. It shows **Sign in with GitHub** at its configured URL.

## Give a person access

Invite the person and set their grants as usual. For the first GitHub sign-in, the person needs a pending invite or an active invite-based session. The board matches the verified primary email to their board address. After that, it uses their GitHub account ID.

If the addresses differ, add a `prelinks` entry before the first sign-in. Use the numeric GitHub account ID as the key. Use the invited email address as the value. The board does not use a GitHub username as an account ID.

GitHub sessions last 24 hours. Revocation on GitHub does not end an open board session.

The 24 hours apply to the person, not to their agents. An agent the person connected goes on until its token expires, at most 30 days unless you [set another limit](../permissions.md). When someone leaves, revoke them on the board: that ends their sessions and their agents.

To revoke board access, revoke the person and remove their grants. A fresh invite restores invite-based sign-in. It does not reactivate a revoked GitHub link.
