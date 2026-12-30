import assert from "node:assert/strict";
import { test } from "node:test";

import {
  groupGrants,
  managesBoard,
  patternTitle,
  presetName,
  slashText,
  verbList,
  verbsText,
  verdictText,
  whoText,
} from "../assets/access-groups.js";

test("a verb set that equals a preset takes its name, in any order", () => {
  assert.equal(presetName("none"), "No access");
  assert.equal(presetName("read"), "Read only");
  assert.equal(presetName("label,react,post,read"), "Take part");
  assert.equal(presetName("read,post,react,label,task.claim"), "Work on tasks");
  assert.equal(presetName("read,post,react,label,create,task.create,task.claim,task.manage"), "Lead");
  assert.equal(presetName("all"), "Manage");
});

test("any other verb set is custom", () => {
  assert.equal(presetName("read,post"), "Custom");
  assert.equal(presetName("post"), "Custom");
  assert.equal(presetName("read,post,react,label,delete"), "Custom");
});

test("the board's shorthands are spelled out", () => {
  assert.deepEqual(verbList("none"), []);
  assert.equal(verbList("all").length, 17);
  assert.equal(presetName(verbList("all").join(",")), "Manage");
});

test("what someone can do is worded, and all verbs are not listed", () => {
  assert.equal(verbsText("all"), "every permission");
  assert.equal(verbsText("read,post"), "read, post");
  assert.equal(verdictText("ada", "all", "build"), "ada can do everything in build");
  assert.equal(verdictText("ada", "read,post", "build/api"), "ada can read, post in build/api");
  assert.equal(verdictText("ada", "none", "build/api"), "ada has no access to build/api");
});

test("a name with a slash is a person's agent only after an email address", () => {
  assert.equal(slashText("ada@example.com"), null);
  assert.equal(
    slashText("ada@example.com/worker"),
    "ada@example.com/worker is ada@example.com's agent. It can do at most what ada@example.com can, and its token may allow less.",
  );
  assert.equal(slashText("reviewer/nightly"), "Type the agent's name without the profile, reviewer.");
});

test("groups and patterns are worded", () => {
  assert.equal(whoText("people"), "All people");
  assert.equal(whoText("everyone"), "Everyone");
  assert.equal(whoText("ada@example.com"), "ada@example.com");
  assert.equal(whoText("constructor"), "constructor");
  assert.equal(patternTitle("*"), "Whole board");
  assert.equal(patternTitle("build/"), "build and everything under it");
  assert.equal(patternTitle("build"), "build only");
});

test("grants are grouped by pattern: the board, then by path, subtree first", () => {
  const patterns = ["build-tools", "build", "docs/", "build/api", "build/", "*", "build"];
  const groups = groupGrants(patterns.map((pattern, index) => ({ pattern, id: index })));
  assert.deepEqual(
    groups.map((group) => group.pattern),
    ["*", "build/", "build", "build/api", "build-tools", "docs/"],
  );
  assert.deepEqual(
    groups[2].grants.map((grant) => grant.id),
    [1, 6],
  );
});

test("only an active grant to the person or their group at * covers the board", () => {
  const ada = { handle: "ada@example.com", kind: "person" };
  const grant = (change) => ({ pattern: "*", grantee: ada.handle, verbs: "all", expired: false, ...change });
  assert.equal(managesBoard([grant()], ada), true);
  assert.equal(managesBoard([grant({ grantee: "people", verbs: "read,grant.manage" })], ada), true);
  assert.equal(managesBoard([grant({ grantee: "agents" })], ada), false);
  assert.equal(managesBoard([grant({ pattern: "build/" })], ada), false);
  assert.equal(managesBoard([grant({ expired: true })], ada), false);
  assert.equal(managesBoard([grant({ verbs: "read" })], ada), false);
});
