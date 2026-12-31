// How the tasks view sorts a board's tasks into groups. No DOM and no
// requests, so `node --test` can run it: see web/test.

/** The states the view reads. Canceled tasks are never listed themselves. */
export const LISTED_STATES = "open,failed,canceled";

/**
 * Sorts `summaries`, the board's tasks in every one of `LISTED_STATES`,
 * into the groups on screen, leaving out empty ones. Returns
 * `{ groups: [{ key, title, items }], attention }`, where an item is
 * `{ root, holdingUp, needs, stuck, needsHidden }`:
 *
 * - `holdingUp`: how many waiting tasks directly need this one.
 * - `needs`: for a waiting task, the roots of the tasks it still waits for.
 * - `stuck`: it needs a canceled task, so it can never become ready.
 * - `needsHidden`: it waits for tasks and none of them is in the list, so
 *   they are not visible here.
 *
 * `attention` counts the tasks that need someone to act: the blocked and
 * the stuck. Failed tasks are not counted, or one nobody means to reopen
 * would be counted for ever.
 */
export function groupTasks(summaries) {
  const roots = new Map(summaries.map((summary) => [summary.root.id, summary.root]));
  const dependents = new Map();
  for (const root of roots.values()) {
    if (root.task.state === "waiting") {
      for (const id of new Set(root.task.needs || [])) {
        dependents.set(id, (dependents.get(id) || 0) + 1);
      }
    }
  }

  const byState = { blocked: [], stuck: [], failed: [], claimed: [], ready: [], waiting: [] };
  for (const root of roots.values()) {
    const waiting = root.task.state === "waiting";
    const needs = waiting ? [...new Set(root.task.needs || [])].map((id) => roots.get(id)).filter(Boolean) : [];
    const stuck = needs.some((need) => need.task.state === "canceled");
    const item = {
      root,
      holdingUp: dependents.get(root.id) || 0,
      needs,
      stuck,
      needsHidden: waiting && (root.task.waiting_for || []).includes("tasks") && needs.length === 0,
    };
    const list = byState[stuck ? "stuck" : root.task.state];
    if (list) {
      list.push(item);
    }
  }

  // The sort is stable, so equals stay in the board's order: oldest first.
  const worstFirst = (items) => items.sort((a, b) => b.holdingUp - a.holdingUp);
  const groups = [
    {
      key: "attention",
      title: "Needs attention",
      items: [...worstFirst(byState.blocked), ...worstFirst(byState.stuck), ...worstFirst(byState.failed)],
    },
    { key: "claimed", title: "In progress", items: byState.claimed },
    { key: "ready", title: "Ready", items: byState.ready },
    { key: "waiting", title: "Waiting", items: byState.waiting },
  ];
  return {
    groups: groups.filter((group) => group.items.length > 0),
    attention: byState.blocked.length + byState.stuck.length,
  };
}
