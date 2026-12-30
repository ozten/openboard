import assert from "node:assert/strict";
import { test } from "node:test";

import {
  activeGrantFor,
  datedEffectText,
  draftOperation,
  effectText,
  endingEffectText,
  endingText,
  granteeOf,
  lockoutStart,
  namesBoard,
  moreText,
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
    "On the whole board, agents with no grant of their own that reaches there can now: nothing. " +
      "This changes nothing for them there.",
  );
  assert.equal(
    effectText({ who: "ada", pattern: "ops", before: "all", after: "none" }),
    "In ops only, ada can now: every permission. After this change: nothing.",
  );
});

test("each thing to confirm is said", () => {
  const preview = { loses_manage: false, leaves_unmanaged: false, loses_read: false, opens_reading: false };
  assert.deepEqual(warningTexts(preview), []);
  const all = { loses_manage: true, leaves_unmanaged: true, loses_read: true, opens_reading: true };
  assert.equal(warningTexts(all).length, 4);
});

test("only a board left unmanaged needs the operator", () => {
  const [own] = warningTexts({ loses_manage: true });
  assert.match(own, /Someone else who manages access there, or the operator, can restore it\./);
  const [, board] = warningTexts({ loses_manage: true, leaves_unmanaged: true });
  assert.equal(
    board,
    "Nobody will manage the whole board. Only the operator can restore a manager, with `openboard admin grant` on the server.",
  );
});

test("an effect that narrower grants or the end qualify says so", () => {
  const effect = { who: "ada", pattern: "*", before: "read", after: "none", varies: true };
  assert.equal(
    effectText(effect),
    "On the whole board, ada can now: read. After this change: nothing, except where a narrower grant applies.",
  );
  const same = { who: "ada", pattern: "ops", before: "none", after: "none", varies: false };
  assert.equal(effectText(same, "the grant ends"), "In ops only, ada can now: nothing. No difference for ada there until the grant ends.");
  assert.equal(endingEffectText({ ...same, after: "read" }), "In ops only, ada goes from nothing to read.");
  assert.equal(endingEffectText(same), "In ops only, ada keeps nothing.");
});

test("a difference that starts later says from when", () => {
  const effect = { who: "ada", pattern: "*", before: "none", after: "read", varies: false, at: "2027-01-06T00:00:00Z" };
  assert.equal(
    datedEffectText(effect, "6 Jan"),
    "From 6 Jan: on the whole board, ada can: read. Without this change: nothing.",
  );
  assert.equal(
    datedEffectText({ ...effect, before: "read" }, "6 Jan"),
    "From 6 Jan: on the whole board, ada can: read, with or without this change.",
  );
  assert.equal(
    effectText({ ...effect, after: "none" }, "6 Jan"),
    "On the whole board, ada can now: nothing. No difference for ada there until 6 Jan.",
  );
});

test("more later moments than are listed are mentioned", () => {
  assert.equal(moreText("ada"), "More changes follow for ada after that.");
});

test("a later lockout says from when if the preview does", () => {
  const grant = (id, more) => ({ id, pattern: "*", grantee: "ada", verbs: "all", expired: false, ...more });
  const until = { who: "ada", before: "all", after: "all", until: "then" };
  const start = (operation, effects, grants) => lockoutStart(operation, { effects }, grants, (iso) => `day ${iso}`);
  const shorten = { change: { id: "g1", verbs: "all", expires_in_secs: 60 } };

  assert.equal(start({ remove: { id: "g1" } }, [], [grant("g1")]), null);
  assert.equal(start({ change: { id: "g1", verbs: "read" } }, [], [grant("g1")]), null);
  assert.equal(start({ remove: { id: "g1" } }, [], [grant("g1"), grant("g2", { expired: true })]), null);
  assert.equal(start(shorten, [until], [grant("g1")]), "From day then");
  assert.equal(start(shorten, [], [grant("g1")]), "Once the grant ends");
  assert.equal(start(shorten, [until], [grant("g1"), grant("g2")]), "Once the grant ends");
  assert.equal(start({ remove: { id: "g1" } }, [], [grant("g1"), grant("g2")]), "Once the grant ends");
  assert.match(warningTexts({ leaves_unmanaged: true }, "Once the grant ends")[0], /^Once the grant ends, nobody will/);
});

test("the board is named exactly, give or take spaces around it", () => {
  assert.ok(namesBoard(" general ", "general"));
  assert.ok(!namesBoard("General", "general"));
  assert.ok(!namesBoard("gener", "general"));
  assert.ok(!namesBoard("", "general"));
});
