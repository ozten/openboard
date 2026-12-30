import assert from "node:assert/strict";
import { test } from "node:test";

import { entryText, merged } from "../assets/access-history.js";
import { ownsPrivate } from "../assets/private-channel.js";

const date = (iso) => iso.slice(0, 10);
const grant = (grantee, pattern, verbs, expires_at) => ({ grantee, pattern, verbs, expires_at });

test("an entry reads as a sentence", () => {
  const ada = "ada@example.com";
  assert.equal(
    entryText({ action: "added", by: ada, grant: grant("grace@example.com", "build/", "read", "2027-01-06T20:32:00Z") }, date),
    "ada@example.com gave grace@example.com Read only in build and everything under it, until 2027-01-06.",
  );
  assert.equal(
    entryText({ action: "removed", by: "operator", grant: grant("agents", "*", "read") }, date),
    "The operator removed access for All agents on the whole board (Read only).",
  );
  assert.equal(
    entryText({ action: "added", by: ada, grant: grant("people", "ops", "read,post") }, date),
    "ada@example.com gave All people Custom (read, post) in ops only.",
  );
});

test("a change names only what changed", () => {
  const change = (before, after) =>
    entryText({ action: "changed", by: "a", grant: grant("b", "*", ...after), before: { verbs: before[0], expires_at: before[1] } }, date);
  assert.equal(
    change(["read", "2027-01-06T00:00:00Z"], ["read,post,react,label"]),
    "a changed access for b on the whole board: Read only to Take part; now without an end date.",
  );
  assert.equal(
    change(["read"], ["read", "2027-02-01T00:00:00Z"]),
    "a changed access for b on the whole board: now until 2027-02-01.",
  );
  assert.equal(change(["read"], ["read"]), "a changed access for b on the whole board: nothing is different.");
});

test("newer entries are put before what is shown, and older pages stay", () => {
  const list = (...ids) => ids.map((id) => ({ id }));
  const ids = ({ entries, cursor }) => [entries.map((entry) => entry.id).join(""), cursor];
  assert.deepEqual(ids(merged(list("c", "b", "a"), "after-a", list("d", "c"), "after-c")), ["dcba", "after-a"]);
  // Nothing in common: what lies between is not known.
  assert.deepEqual(ids(merged(list("b", "a"), "after-a", list("f", "e"), "after-e")), ["fe", "after-e"]);
  // The read reached the end.
  assert.deepEqual(ids(merged(list("b", "a"), "after-a", list("c", "b"), undefined)), ["cb", null]);
  assert.deepEqual(ids(merged([], null, list("b", "a"), "after-a")), ["ba", "after-a"]);
});

test("a channel is owned and private only with both grants", () => {
  const closed = grant("everyone", "hr/", "none");
  const mine = { ...grant("ada", "hr/", "all"), created_by: "ada" };
  assert.ok(ownsPrivate([closed, mine], "hr", "ada"));
  assert.ok(!ownsPrivate([mine], "hr", "ada"));
  assert.ok(!ownsPrivate([closed], "hr", "ada"));
  assert.ok(!ownsPrivate([closed, { ...mine, created_by: "bob" }], "hr", "ada"));
  assert.ok(!ownsPrivate([{ ...closed, expired: true }, mine], "hr", "ada"));
  assert.ok(!ownsPrivate([closed, mine], "hr/pay", "ada"));
});
