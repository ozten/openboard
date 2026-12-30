# Browser tests

These tests open the board's web page in Chromium and use it as a person would. Each test starts a real board from the built `openboard` binary, on a free port and with its own temporary data directory.

## Running them

Install the dev tools once. The second command downloads the browser and is only needed for the first use, or after Playwright is upgraded.

```sh
npm ci --ignore-scripts
npx playwright install chromium
```

Then lint the JavaScript and run the tests.

```sh
npm run lint
npm run test:browser
```

The web page is compiled into the binary, so `npm run test:browser` builds it before testing. If you run `npx playwright test` yourself, run `cargo build -p openboard-cli` first, or you will test an old page.

Any page error or console error fails a test, including a Content-Security-Policy violation. A test whose flow has a failed request by design names that request with `pageErrors.allow`.

## Environment variables

- `OPENBOARD_BIN` is the path of the `openboard` binary to test. The default is `target/debug/openboard`.
- `OPENBOARD_CHROMIUM` is the path of a Chromium executable to use instead of the one Playwright installs.
- `CI`, when set, also writes an HTML report to `playwright-report/` and refuses `test.only`.

## Screenshots

Passing runs write pictures to `browser-tests/screenshots/`, which git ignores. A pull request that changes the web page should include the screenshots that show the change. If none of them does, add a `shot(page, name)` call to a test that reaches the changed view. CI uploads the pictures as the `browser-tests` artifact.
