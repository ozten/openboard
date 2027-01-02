import assert from "node:assert/strict";
import { test } from "node:test";

import { allowedActions } from "../assets/task-actions.js";

const me = { id: "act_ada", kind: "person", handle: "ada" };
const other = { id: "act_bo", kind: "person", handle: "bo" };
const EVERY = "read,post,task.create,task.claim,task.manage";

const actions = (task, { verbs = EVERY, held = false, as = me } = {}) =>
  allowedActions({ task: { creator: other, ...task }, me: as, verbs, held });

test("nothing is offered before the verbs are read, or without task verbs", () => {
  for (const state of ["ready", "blocked", "failed", "claimed"]) {
    assert.deepEqual(actions({ state }, { verbs: null, held: true }), []);
  }
  assert.deepEqual(actions({ state: "blocked", creator: me }, { verbs: "read,post" }), []);
  assert.deepEqual(actions({ state: "ready" }, { verbs: "none" }), []);
});

test("each state offers its actions, with cancel last", () => {
  assert.deepEqual(actions({ state: "blocked" }), ["unblock", "cancel"]);
  assert.deepEqual(actions({ state: "failed" }), ["reopen", "cancel"]);
  assert.deepEqual(actions({ state: "ready" }), ["claim", "cancel"]);
  assert.deepEqual(actions({ state: "waiting" }), ["cancel"]);
  assert.deepEqual(actions({ state: "completed" }), []);
  assert.deepEqual(actions({ state: "canceled" }), []);
});

test("all is every verb", () => {
  assert.deepEqual(actions({ state: "ready" }, { verbs: "all" }), ["claim", "cancel"]);
});

test("only the claim this tab holds can be settled", () => {
  assert.deepEqual(actions({ state: "claimed" }, { held: true }), [
    "complete",
    "block",
    "fail",
    "release",
    "cancel",
  ]);
  assert.deepEqual(actions({ state: "claimed" }), ["cancel"]);
  assert.deepEqual(actions({ state: "claimed" }, { held: true, verbs: "read,task.claim" }), [
    "complete",
    "block",
    "fail",
    "release",
  ]);
});

test("an intake channel offers no claim", () => {
  const input = { task: { state: "ready", creator: other }, me, verbs: EVERY, held: false, intake: true };
  assert.deepEqual(allowedActions(input), ["cancel"]);
});

test("the creator needs task.create, anyone else task.manage", () => {
  const verbs = "read,task.create";
  assert.deepEqual(actions({ state: "blocked", creator: me }, { verbs }), ["unblock", "cancel"]);
  assert.deepEqual(actions({ state: "blocked" }, { verbs }), []);
  assert.deepEqual(actions({ state: "blocked", creator: me }, { verbs: "read,task.claim" }), []);
});

test("without a profile, a principal is the creator of what its profiles created", () => {
  const verbs = "task.create";
  const local = { id: "act_local", kind: "local", handle: "local" };
  const lead = { id: "act_lead", kind: "local", handle: "local/lead", profile: "lead" };
  assert.deepEqual(actions({ state: "failed", creator: lead }, { verbs, as: local }), ["reopen", "cancel"]);
  assert.deepEqual(actions({ state: "failed", creator: local }, { verbs, as: lead }), []);
  const agent = { id: "act_agent", kind: "agent", handle: "ada/worker" };
  assert.deepEqual(actions({ state: "failed", creator: agent }, { verbs }), []);
  const namesake = { id: "act_ns", kind: "agent", handle: "ada" };
  assert.deepEqual(actions({ state: "failed", creator: namesake }, { verbs }), []);
});

test("a task kept for someone else is not offered to claim", () => {
  const claim = (assignee, as) => actions({ state: "ready", assignee }, { verbs: "task.claim", as });
  assert.deepEqual(claim("ada"), ["claim"]);
  assert.deepEqual(claim("@Ada"), ["claim"]);
  assert.deepEqual(claim("bo"), []);
  assert.deepEqual(claim("ada/worker"), []);
  const worker = { id: "act_w", kind: "person", handle: "ada/worker", profile: "worker" };
  assert.deepEqual(claim("ada/worker", worker), ["claim"]);
  assert.deepEqual(claim("ada", worker), ["claim"]);
});
