// The tasks view: every task on the board that is not finished, and the
// failed ones, grouped by what they need. It only reads; a task is answered
// in its thread. How tasks are sorted is task-groups.js.
//
// The badge beside the Tasks link is always on screen, so the list is read
// whether or not the view is open.

import * as api from "./api.js";
import { h, keepFocus, kindBadge, snippet, taskBadge, timeElement, until } from "./dom.js";
import { LISTED_STATES, groupTasks } from "./task-groups.js";

const TASKS_PER_PAGE = 500;

/**
 * `getBoard` names the board on screen. `taskUrl(id)` is the address of a
 * task in this view, and `isShown(id)` says whether its thread is open.
 */
export function createTasksView({ getBoard, taskUrl, isShown }) {
  const el = {
    badge: document.getElementById("tasks-badge"),
    count: document.getElementById("tasks-count"),
    list: document.getElementById("task-groups"),
    empty: document.getElementById("tasks-empty"),
  };
  /** What `groupTasks` made of the latest list, or null before the first. */
  let sorted = null;
  /** IDs of the tasks listed. */
  let listed = new Set();
  let failed = false;
  /** Number of the latest read. An older one still in flight is ignored. */
  let latest = 0;

  /** Another board, or nobody signed in: forget everything. */
  function reset() {
    latest += 1;
    sorted = null;
    listed = new Set();
    failed = false;
    render();
  }

  /**
   * Reads the whole list again. If any page fails nothing changes, since
   * part of a list could leave out the very task that is blocked.
   */
  async function refresh() {
    latest += 1;
    const read = latest;
    const board = getBoard();
    const summaries = [];
    let cursor = null;
    try {
      do {
        const page = await api.listTasks(board, { state: LISTED_STATES, limit: TASKS_PER_PAGE, cursor });
        if (read !== latest) {
          return;
        }
        // The board drops tasks in channels we cannot read from a page it
        // has already cut, so only a missing cursor means the end.
        summaries.push(...page.tasks);
        cursor = page.next_cursor || null;
      } while (cursor);
    } catch (error) {
      if (read !== latest) {
        return;
      }
      failed = true;
      render();
      throw error;
    }
    failed = false;
    sorted = groupTasks(summaries);
    listed = new Set(sorted.groups.flatMap((group) => group.items.map((item) => item.root.id)));
    render();
  }

  function render() {
    const attention = sorted ? sorted.attention : 0;
    el.count.textContent = String(attention);
    el.badge.hidden = attention === 0;
    const groups = sorted ? sorted.groups : [];
    keepFocus(el.list, () => {
      el.list.replaceChildren(...groups.map(groupSection));
    });
    let empty = "";
    if (!sorted) {
      empty = failed ? "The tasks could not be loaded." : "Loading tasks…";
    } else if (groups.length === 0) {
      empty = "No open tasks.";
    }
    el.empty.textContent = empty;
    el.empty.hidden = empty === "";
  }

  function groupSection(group) {
    const id = `task-group-${group.key}`;
    return h(
      "section",
      { class: "task-group", "aria-labelledby": id },
      h("h3", { id, class: "task-group-title" }, group.title, " ", h("span", { text: String(group.items.length) })),
      h("ul", { class: "nav-list" }, ...group.items.map(taskItem)),
    );
  }

  function taskItem(item) {
    const { root } = item;
    const { task } = root;
    // A link cannot hold another, so what the task needs follows its link.
    return h(
      "li",
      null,
      h(
        "a",
        {
          class: "nav-item",
          href: taskUrl(root.id),
          "aria-current": isShown(root.id) ? "true" : null,
          dataset: { route: "", fk: `task ${root.id}` },
        },
        h(
          "span",
          { class: "nav-meta" },
          taskBadge(task.state),
          task.block_kind && h("span", { class: "task-kind", text: task.block_kind }),
          task.state === "waiting" &&
            task.not_before &&
            until(task.not_before, h("span", { class: "task-until" }, "not before ", timeElement(task.not_before, "clock"))),
          h("span", null, "since ", timeElement(task.changed_at, "clock")),
        ),
        briefLine(root),
        task.reason && h("span", { class: "task-reason", text: snippet(task.reason) }),
        h(
          "span",
          { class: "nav-meta" },
          h("span", { text: `#${root.channel}` }),
          h("span", null, "by ", task.creator.handle, " ", kindBadge(task.creator.kind)),
          task.holder && h("span", null, "held by ", h("span", { class: "handle", text: task.holder.handle })),
          task.lease_until && h("span", null, "lease until ", timeElement(task.lease_until, "clock")),
          task.assignee && h("span", { text: `kept for ${task.assignee}` }),
          item.holdingUp > 0 &&
            h("span", {
              class: "task-holding",
              text: `holding up ${item.holdingUp} ${item.holdingUp === 1 ? "task" : "tasks"}`,
            }),
        ),
      ),
      item.stuck && h("p", { class: "task-stuck", text: "Needs a canceled task, so it can never become ready." }),
      item.needsHidden && h("p", { class: "task-needs", text: "Needs a task that is not visible to you." }),
      item.needs.length > 0 &&
        h(
          "ul",
          { class: "task-needs", "aria-label": "Needs" },
          ...item.needs.map((need) => needItem(root, need)),
        ),
    );
  }

  function needItem(root, need) {
    return h(
      "li",
      null,
      taskBadge(need.task.state),
      " ",
      h("a", {
        href: taskUrl(need.id),
        dataset: { route: "", fk: `need ${root.id} ${need.id}` },
        text: need.deleted_at ? "Deleted message" : snippet(need.text),
      }),
    );
  }

  function briefLine(root) {
    return root.deleted_at
      ? h("span", { class: "snippet tombstone", text: "Deleted message" })
      : h("span", { class: "snippet", text: snippet(root.text) });
  }

  return { refresh, render, reset, lists: (id) => listed.has(id) };
}
