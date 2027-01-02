// Which task buttons a person is shown. No DOM and no requests, so
// `node --test` can run it: see web/test. The board decides for itself; this
// only keeps buttons that would be refused off the page.

import { principalHandle } from "./dom.js";

function isCreator(task, me) {
  if (task.creator.id === me.id) {
    return true;
  }
  return !me.profile && task.creator.kind === me.kind && principalHandle(task.creator) === me.handle;
}

function keptForMe(assignee, me) {
  const wanted = assignee.replace(/^@/, "").toLowerCase();
  return [me.handle, principalHandle(me)].some((handle) => handle.toLowerCase() === wanted);
}

/** Whether `verbs`, as the board writes them, include `verb`. False until they are read. */
export function hasVerb(verbs, verb) {
  return Boolean(verbs) && (verbs === "all" || verbs.split(",").includes(verb));
}

/**
 * The actions on `task` for `me`, who holds `verbs` in its channel (a comma
 * separated string, or null until read). `held` says this tab has the claim
 * with the task's epoch, and `intake` that the channel takes no claims.
 */
export function allowedActions({ task, me, verbs, held, intake }) {
  if (!verbs) {
    return [];
  }
  const has = (verb) => hasVerb(verbs, verb);
  const mayChange = has("task.manage") || (has("task.create") && isCreator(task, me));
  const actions = [];
  if (task.state === "blocked" && mayChange) {
    actions.push("unblock");
  }
  if (task.state === "failed" && mayChange) {
    actions.push("reopen");
  }
  if (task.state === "ready" && !intake && has("task.claim") && (!task.assignee || keptForMe(task.assignee, me))) {
    actions.push("claim");
  }
  if (task.state === "claimed" && held) {
    actions.push("complete", "block", "fail", "release");
  }
  if (!["completed", "canceled"].includes(task.state) && mayChange) {
    actions.push("cancel");
  }
  return actions;
}
