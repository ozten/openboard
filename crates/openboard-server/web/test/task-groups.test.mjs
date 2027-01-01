import assert from "node:assert/strict";
import { test } from "node:test";

import { groupTasks } from "../assets/task-groups.js";

const task = (id, state, needs = [], waitingFor = state === "waiting" ? ["tasks"] : undefined) => ({
  root: { id, text: id, task: { state, needs, waiting_for: waitingFor } },
  reply_count: 0,
});

/** Group keys to item IDs, for comparing whole answers. */
const shape = ({ groups }) =>
  Object.fromEntries(groups.map((group) => [group.key, group.items.map((item) => item.root.id)]));

const find = ({ groups }, id) => groups.flatMap((group) => group.items).find((item) => item.root.id === id);

test("no tasks make no groups", () => {
  assert.deepEqual(groupTasks([]), { groups: [], attention: 0 });
});

test("groups come in order of urgency, oldest task first within each", () => {
  const sorted = groupTasks([
    task("w", "waiting", ["r1"]),
    task("r1", "ready"),
    task("f", "failed"),
    task("c", "claimed"),
    task("r2", "ready"),
    task("b", "blocked"),
  ]);
  assert.deepEqual(sorted.groups.map((group) => group.key), ["attention", "claimed", "ready", "waiting"]);
  assert.deepEqual(shape(sorted), { attention: ["b", "f"], claimed: ["c"], ready: ["r1", "r2"], waiting: ["w"] });
});

test("the blocked task holding up the most others comes first", () => {
  const sorted = groupTasks([
    task("b1", "blocked"),
    task("b2", "blocked"),
    task("b3", "blocked"),
    task("w1", "waiting", ["b3", "b2"]),
    task("w2", "waiting", ["b3"]),
  ]);
  assert.deepEqual(shape(sorted).attention, ["b3", "b2", "b1"]);
  assert.equal(find(sorted, "b3").holdingUp, 2);
  assert.equal(find(sorted, "b1").holdingUp, 0);
});

test("only waiting tasks count as held up", () => {
  const sorted = groupTasks([task("f", "failed"), task("c", "canceled", ["f"])]);
  assert.equal(find(sorted, "f").holdingUp, 0);
});

test("a task that needs a canceled one needs attention and is counted", () => {
  const sorted = groupTasks([
    task("gone", "canceled"),
    task("f", "failed"),
    task("w", "waiting", ["gone"]),
    task("b", "blocked"),
  ]);
  assert.deepEqual(shape(sorted), { attention: ["b", "w", "f"] });
  assert.equal(find(sorted, "w").stuck, true);
  assert.equal(sorted.attention, 2);
});

test("canceled tasks are not listed and failed ones are not counted", () => {
  const sorted = groupTasks([task("gone", "canceled"), task("f", "failed")]);
  assert.deepEqual(shape(sorted), { attention: ["f"] });
  assert.equal(sorted.attention, 0);
});

test("a waiting task names what it waits for, not what has completed", () => {
  const sorted = groupTasks([task("r", "ready"), task("w", "waiting", ["done", "r"])]);
  assert.deepEqual(find(sorted, "w").needs.map((root) => root.id), ["r"]);
  assert.equal(find(sorted, "w").needsHidden, false);
});

test("a waiting task with nothing visible to wait for says so", () => {
  const item = find(groupTasks([task("w", "waiting", ["elsewhere"])]), "w");
  assert.equal(item.needsHidden, true);
  assert.equal(item.stuck, false);
});

test("a task waiting only for its time does not say a task is hidden", () => {
  const item = find(groupTasks([task("w", "waiting", ["done"], ["time"])]), "w");
  assert.deepEqual(item.needs, []);
  assert.equal(item.needsHidden, false);
});

test("a task waiting for its time and a task it cannot see says both", () => {
  const item = find(groupTasks([task("w", "waiting", ["elsewhere"], ["time", "tasks"])]), "w");
  assert.equal(item.needsHidden, true);
});

test("a task listed twice, or in a state this page does not know, does no harm", () => {
  const sorted = groupTasks([task("r", "ready"), task("r", "ready"), task("x", "paused")]);
  assert.deepEqual(shape(sorted), { ready: ["r"] });
});
