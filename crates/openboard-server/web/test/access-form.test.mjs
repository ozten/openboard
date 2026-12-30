import assert from "node:assert/strict";
import { test } from "node:test";

import {
  activeGrantFor,
  draftOperation,
  effectText,
  endingText,
  granteeOf,
  patternFor,
  verbsFor,
  warningTexts,
} from "../assets/access-form.js";

const draft = { who: "grace@example.com", where: "subtree", channel: "build", can: "Read only", checked: [], until: "none" };

test("the groups are chosen by their names", () => {
  assert.equal(granteeOf("All people"), "people");
  assert.equal(granteeOf(" all agents "), "agents");
  assert.equal(granteeOf("Everyone"), "everyone");
  assert.equal(granteeOf(" grace@example.com "), "grace@example.com");
});

test("where becomes a pattern", () => {
  assert.deepEqual(patternFor("board", ""), { pattern: "*" });
  assert.deepEqual(patternFor("subtree", "build/"), { pattern: "build/" });
  assert.deepEqual(patternFor("channel", "build/"), { pattern: "build" });
  assert.equal(patternFor("subtree", " "), null);
  assert.match(patternFor("channel", "*").problem, /Whole board/);
});

test("a choice becomes the verbs the board takes", () => {
  assert.equal(verbsFor("No access", []), "none");
  assert.equal(verbsFor("Take part", []), "read,post,react,label");
  assert.equal(verbsFor("Manage", []), "all");
  assert.equal(verbsFor("Custom", ["read", "delete"]), "read,delete");
  assert.equal(verbsFor("Custom", []), null);
});

test("a complete form asks for an addition", () => {
  assert.deepEqual(draftOperation({ ...draft, until: "7" }), {
    operation: { add: { pattern: "build/", grantee: "grace@example.com", verbs: "read", expires_in_secs: 604800 } },
  });
  assert.equal(draftOperation({ ...draft, who: "" }), null);
  assert.equal(draftOperation({ ...draft, channel: "" }), null);
});

test("a name with a slash is refused with what to type instead", () => {
  assert.deepEqual(draftOperation({ ...draft, who: "reviewer/nightly" }), {
    problem: "Type the agent's name without the profile, reviewer.",
  });
});

test("a change keeps, lifts or sets the end", () => {
  const of = (until) => draftOperation({ ...draft, id: "g1", until }).operation.change;
  assert.deepEqual(of("keep"), { id: "g1", verbs: "read" });
  assert.deepEqual(of("none"), { id: "g1", verbs: "read", no_expiry: true });
  assert.deepEqual(of("1"), { id: "g1", verbs: "read", expires_in_secs: 86400 });
  assert.equal(endingText({ change: of("keep") }), null);
  assert.equal(endingText({ change: of("1") }), "The grant will end 1 day after you save.");
});

test("only an active grant for the same who and where is a duplicate", () => {
  const grants = [
    { id: "g1", grantee: "Ada@example.com", pattern: "build/", expired: true },
    { id: "g2", grantee: "Ada@example.com", pattern: "build/", expired: false },
  ];
  assert.equal(activeGrantFor(grants, "ada@example.com", "build/").id, "g2");
  assert.equal(activeGrantFor(grants, "ada@example.com", "build"), undefined);
});

test("an effect says what can be done now and after", () => {
  assert.equal(
    effectText({ who: "grace@example.com", pattern: "build/", before: "read,post", after: "read" }),
    "In build and everything under it, grace@example.com can now: read, post. After this change: read.",
  );
  assert.equal(
    effectText({ who: "agents", pattern: "*", before: "none", after: "none" }),
    "On the whole board, agents with no grant of their own can now: nothing. " +
      "This changes nothing for agents with no grant of their own there.",
  );
  assert.equal(
    effectText({ who: "ada", pattern: "ops", before: "all", after: "none" }),
    "In ops only, ada can now: every permission. After this change: nothing.",
  );
});

test("each thing to confirm is said", () => {
  const preview = { loses_manage: false, leaves_unmanaged: false, opens_reading: false };
  assert.deepEqual(warningTexts(preview), []);
  assert.equal(warningTexts({ loses_manage: true, leaves_unmanaged: true, opens_reading: true }).length, 3);
});
