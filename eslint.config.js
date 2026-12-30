// Lint only: there is no formatter and there are no stylistic rules.

import js from "@eslint/js";
import { defineConfig, globalIgnores } from "eslint/config";
import globals from "globals";

export default defineConfig([
  globalIgnores([
    "**/target/",
    "**/node_modules/",
    "**/test-results/",
    "**/playwright-report/",
    ".openboard/",
    ".claude/",
  ]),
  {
    files: ["**/*.js", "**/*.mjs"],
    extends: [js.configs.recommended],
    linterOptions: { reportUnusedDisableDirectives: "error" },
    rules: {
      // `x == null` is the one loose comparison allowed: it asks for null or undefined.
      eqeqeq: ["error", "always", { null: "ignore" }],
      "no-var": "error",
      "prefer-const": "error",
    },
  },
  {
    files: ["crates/openboard-server/web/assets/*.js"],
    languageOptions: { sourceType: "module", globals: globals.browser },
  },
  {
    // The page's logic that needs no browser, run by `node --test`.
    files: ["crates/openboard-server/web/test/*.mjs"],
    languageOptions: { sourceType: "module", globals: globals.node },
  },
  {
    files: ["website/site.js"],
    languageOptions: { sourceType: "script", globals: globals.browser },
  },
  {
    files: ["sdk/typescript/**/*.js", "*.config.js"],
    languageOptions: { sourceType: "module", globals: globals.node },
  },
  {
    // Functions passed to page.evaluate run in the browser.
    files: ["browser-tests/**/*.js"],
    languageOptions: { sourceType: "module", globals: { ...globals.node, ...globals.browser } },
    // Playwright reads a fixture's needs from its first parameter, so one with none is written `{}`.
    rules: { "no-empty-pattern": ["error", { allowObjectPatternsAsParameters: true }] },
  },
]);
