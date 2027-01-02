// The thread pane: a root message and its replies, the actions on each
// message, the buttons on a task, and the reply box.

import * as api from "./api.js";
import {
  TASK_LABEL,
  focusKey,
  h,
  keepFocus,
  kindBadge,
  kindName,
  principalHandle,
  snippet,
  taskBadge,
  timeElement,
  until,
} from "./dom.js";
import { bindSendForm, clearError, newIdempotencyKey, showError } from "./forms.js";
import { allowedActions, hasVerb } from "./task-actions.js";

/** How a reaction name is drawn. A name that is not here is drawn as `:name:`. */
const REACTION_CHARACTERS = {
  thumbsup: "\u{1F44D}",
  "+1": "\u{1F44D}",
  thumbsdown: "\u{1F44E}",
  "-1": "\u{1F44E}",
  heart: "❤️",
  eyes: "\u{1F440}",
  check: "✅",
  question: "❓",
  tada: "\u{1F389}",
  rocket: "\u{1F680}",
};
/** The reactions offered for adding. */
const OFFERED_REACTIONS = ["thumbsup", "heart", "eyes", "check", "question"];
/** Closer to the end than this counts as reading the newest messages. */
const NEAR_BOTTOM_PX = 80;
/** A message taller than this is cut to the height set in app.css, behind "Show more". */
const COLLAPSE_ABOVE_PX = 640;
const MAX_MENTION_CHIPS = 6;

const CONFLICT_ON_EDIT = {
  message:
    "This message changed while you were editing it. Your text is kept here. " +
    "Cancel to see the newer version, or save again to replace it.",
};
const CONFLICT_ON_DELETE = {
  message: "This message changed after it was loaded, so it was not deleted. Read it again, then delete it.",
};
const BAD_LABEL = { message: "Write a label as key=value, for example status=done." };
const TASK_CHANGED = {
  message:
    "This task changed while the form was open. Its newer version is now shown above. " +
    "Read it, then press again to go ahead.",
};
const ACTION_LABELS = {
  unblock: "Unblock",
  reopen: "Reopen",
  claim: "Claim",
  complete: "Complete",
  block: "Block",
  fail: "Fail",
  release: "Release",
  cancel: "Cancel task",
};
const REPLIED_THEN_CHANGED = {
  message:
    "Your reply was posted, but the task changed before anything else was done. " +
    "Its newer version is now shown above. Read it, then press again to go ahead.",
};
const CLAIM_ENDED = "Your claim on this task ended.";
/**
 * The actions that open a form. `guarded` ones are not sent when the task
 * changed under the form, and `held` ones end this tab's claim.
 */
const TASK_FORMS = {
  unblock: {
    title: "Unblock this task",
    field: "Reply (optional)",
    submit: "Unblock",
    submitWithText: "Reply and unblock",
    reply: true,
    guarded: true,
  },
  reopen: {
    title: "Reopen this task",
    field: "Reply (optional)",
    submit: "Reopen",
    submitWithText: "Reply and reopen",
    reply: true,
    guarded: true,
  },
  complete: {
    title: "Complete this task",
    field: "Result (optional)",
    submit: "Complete",
    body: (text) => (text.trim() ? { result: text } : {}),
    guarded: true,
    held: true,
  },
  block: {
    title: "Block this task",
    field: "What do you need?",
    required: true,
    submit: "Block",
    body: (reason) => ({ reason, kind: "needs_input" }),
    held: true,
  },
  fail: {
    title: "Fail this task",
    field: "Reason",
    required: true,
    submit: "Fail",
    body: (reason) => ({ reason }),
    held: true,
  },
  cancel: {
    title: "Cancel this task",
    field: "Reason",
    required: true,
    submit: "Cancel task",
    body: (reason) => ({ reason }),
    warning: "Canceling is final: a canceled task cannot be reopened.",
    dismiss: "Keep task",
    danger: true,
    guarded: true,
  },
};
/** Refusals that mean the person's verbs may not be what was read. */
const VERBS_MAY_HAVE_CHANGED = ["forbidden", "not_task_creator"];

/** What a person deciding about a task has seen of it. A renewal changes none of this. */
function taskSeen({ task, revision }) {
  return JSON.stringify([task.state, task.epoch, task.changed_at, task.reason, task.brief_revision, revision]);
}

/** The task is no longer what the person saw, as `thread` now has it. */
class TaskMoved extends Error {
  constructor(thread) {
    super("The task changed.");
    this.thread = thread;
  }
}

function withoutLease(message) {
  return JSON.stringify(message.task ? { ...message, task: { ...message.task, lease_until: null } } : message);
}

function reactionText(name) {
  return Object.hasOwn(REACTION_CHARACTERS, name) ? REACTION_CHARACTERS[name] : `:${name}:`;
}

/**
 * Puts a message's rendered Markdown into the page.
 *
 * This is the only place in the UI that parses a string as HTML, and the
 * only string it may be given is `Message.html`, which the server built
 * through its sanitising allowlist. Nothing else goes through here.
 */
function insertSanitisedMessageHtml(container, messageHtml) {
  container.innerHTML = messageHtml;
}

/**
 * Creates the thread view over the elements of the thread pane.
 *
 * `getMe()` returns the signed-in actor. `onLoaded(thread)` is called when
 * a thread is first shown.
 */
export function createThreadView({ getMe, onLoaded, dotFor, claims, isIntake, notify }) {
  const el = {
    title: document.getElementById("thread-title"),
    scroll: document.getElementById("thread-scroll"),
    empty: document.getElementById("thread-empty"),
    messages: document.getElementById("thread-messages"),
    announce: document.getElementById("thread-announce"),
    jump: document.getElementById("jump-latest"),
    replyForm: document.getElementById("reply-form"),
    replyText: document.getElementById("reply-text"),
    replyError: document.getElementById("reply-error"),
    mentionRow: document.getElementById("mention-row"),
  };

  /** The thread on screen: `{ board, id, thread, cards, participants, verbs, askedVerbs, verbsAt, verbsRead }`. */
  let current = null;
  /** Unsent replies by thread, so moving between threads loses nothing. */
  const drafts = new Map();
  /**
   * Idempotency keys of replies sent with a task change, by task and actor and
   * then by text. Kept off the card, which leaving the thread throws away.
   */
  const replyKeys = new Map();

  const draftKey = (view) => `${view.board}\n${view.id}`;

  /**
   * Message bodies and their cards. A body is measured whenever its size
   * changes, which is also when its pane first becomes visible, and a
   * very tall one is collapsed.
   */
  const bodyCards = new WeakMap();
  const bodySizes = new ResizeObserver((entries) => {
    for (const entry of entries) {
      const card = bodyCards.get(entry.target);
      if (card && card.body === entry.target) {
        fitBody(card);
      }
    }
  });

  // ----- Opening, closing and refreshing ---------------------------------

  function open(board, id) {
    if (current && current.board === board && current.id === id) {
      return refresh();
    }
    close();
    current = { board, id, thread: null, cards: new Map(), participants: null, verbs: null, askedVerbs: false, verbsAt: null, verbsRead: 0 };
    el.empty.textContent = "Loading the thread…";
    return refresh();
  }

  function close() {
    if (current) {
      if (el.replyText.value) {
        drafts.set(draftKey(current), el.replyText.value);
      } else {
        drafts.delete(draftKey(current));
      }
      if (current.thread) {
        claims.clearLost(current.board, current.thread.root.id);
      }
    }
    current = null;
    bodySizes.disconnect();
    el.messages.replaceChildren();
    el.announce.textContent = "";
    el.mentionRow.replaceChildren();
    el.replyText.value = "";
    clearError(el.replyError);
    el.replyForm.hidden = true;
    el.jump.hidden = true;
    el.title.textContent = "Thread";
    el.empty.textContent = "Select a thread to read it.";
    el.empty.hidden = false;
  }

  /** Closes the thread and forgets every unsent reply. For the end of a session. */
  function reset() {
    close();
    drafts.clear();
    replyKeys.clear();
  }

  /** True when the open thread is the one with this root or message ID. */
  function showing(threadId) {
    if (!current) {
      return false;
    }
    return current.id === threadId || (current.thread !== null && current.thread.root.id === threadId);
  }

  /** Fetches the open thread again and redraws what changed. */
  async function refresh() {
    const view = current;
    if (!view) {
      return;
    }
    let thread;
    try {
      thread = await api.getThread(view.board, view.id);
    } catch (error) {
      if (current !== view) {
        return;
      }
      if (!view.thread) {
        el.empty.textContent =
          error.code === "not_found" ? "This thread does not exist on this board." : "The thread could not be loaded.";
        if (error.code === "not_found") {
          return;
        }
      }
      throw error;
    }
    if (current !== view) {
      return;
    }
    const first = view.thread === null;
    view.thread = thread;
    draw(view, first);
    if (first) {
      onLoaded(thread);
    }
  }

  function draw(view, first) {
    const me = getMe();
    const stick = first || nearBottom();
    const arrived = [];
    keepFocus(el.messages, () => {
      for (const message of [view.thread.root, ...view.thread.replies]) {
        const signature = JSON.stringify(message);
        const card = view.cards.get(message.id);
        if (!card) {
          const added = { message, signature, mode: null, error: null, node: null, body: null, more: null, expanded: false };
          added.node = buildCard(view, added);
          view.cards.set(message.id, added);
          el.messages.append(added.node);
          arrived.push(message);
        } else if (card.signature !== signature) {
          const renewed = withoutLease(card.message) === withoutLease(message);
          card.message = message;
          card.signature = signature;
          // A card with an open form keeps what the person is typing; it
          // is redrawn from the newest message when the form closes.
          if (renewed) {
            // Only the time moves, so that focus stays where it is.
            card.node.querySelector(".task-lease time")?.replaceWith(timeElement(message.task.lease_until, "clock"));
          } else if (!card.mode) {
            redrawInPlace(view, card);
          }
        }
      }
    });
    el.title.textContent = view.thread.root.channel;
    el.empty.hidden = true;
    el.replyForm.hidden = false;
    drawMentionRow(view, me);
    if (first) {
      el.replyText.value = drafts.get(draftKey(view)) || "";
    }
    if (stick) {
      scrollToEnd();
    } else if (arrived.length > 0) {
      el.jump.hidden = false;
    }
    const fromOthers = arrived.filter((message) => message.by.id !== me.id);
    if (!first && fromOthers.length > 0) {
      el.announce.textContent = `New reply from ${fromOthers[fromOthers.length - 1].by.handle}`;
    }
    followTask(view);
  }

  /** Reads the verbs a task's buttons depend on, and checks a claim the task no longer shows. */
  function followTask(view) {
    const { id, task } = view.thread.root;
    if (!task) {
      return;
    }
    if (!view.askedVerbs || view.verbsAt !== task.changed_at) {
      loadVerbs(view);
    }
    const claim = claims.peek(view.board, id);
    if (claim && task.epoch >= claim.epoch && (task.state !== "claimed" || task.epoch !== claim.epoch)) {
      claims.renew(view.board, id);
    }
  }

  /** The verbs read before stay in use until the new ones arrive. */
  async function loadVerbs(view) {
    const read = ++view.verbsRead;
    view.askedVerbs = true;
    view.verbsAt = view.thread.root.task.changed_at;
    let verbs;
    try {
      verbs = (await api.explain(view.board, view.thread.root.channel)).verbs;
    } catch (error) {
      verbs = error.transient ? view.verbs : null;
      if (read === view.verbsRead) {
        view.askedVerbs = !error.transient;
      }
    }
    if (read === view.verbsRead && verbs !== view.verbs) {
      view.verbs = verbs;
      redrawRoot(view);
    }
  }

  /** Redraws the root card, unless a form is open on it. */
  function redrawRoot(view) {
    const card = current === view && view.thread && view.cards.get(view.thread.root.id);
    if (card && !card.mode) {
      redrawInPlace(view, card);
    }
  }

  /**
   * Redraws a card nobody here asked to change. Focus stays on the same
   * control, or on the card when that control is gone.
   */
  function redrawInPlace(view, card) {
    const focused = card.node.contains(document.activeElement);
    keepFocus(el.messages, () => redraw(view, card));
    if (focused && !card.node.contains(document.activeElement)) {
      card.node.focus({ preventScroll: true });
    }
  }

  /** A claim of this tab was made, renewed or lost. */
  function claimChanged({ board, id, taken, lost }) {
    const view = current;
    if (!view || view.board !== board || !view.thread || view.thread.root.id !== id) {
      return;
    }
    if (taken || lost) {
      redrawRoot(view);
    }
    if (lost) {
      el.announce.textContent = CLAIM_ENDED;
    }
    // A failed read here is made good by the next event or renewal.
    refresh().catch(() => {});
  }

  /** The channel list may say something new about claiming here. */
  function channelsChanged() {
    const card = current?.thread && current.cards.get(current.thread.root.id);
    if (card && card.message.task && card.intake !== isIntake(current.thread.root.channel)) {
      redrawRoot(current);
    }
  }

  /** Closes task forms and removes task buttons: they were someone else's. */
  function dropTaskForms() {
    if (!current) {
      return;
    }
    current.verbs = null;
    current.askedVerbs = false;
    current.verbsRead += 1;
    for (const card of current.cards.values()) {
      if (card.mode?.startsWith("task-")) {
        card.mode = null;
        card.form = null;
        redrawInPlace(current, card);
      }
    }
    redrawRoot(current);
  }

  function redraw(view, card) {
    if (card.body) {
      bodySizes.unobserve(card.body);
    }
    const node = buildCard(view, card);
    card.node.replaceWith(node);
    card.node = node;
  }

  /** Collapses a card's body when it is very tall and not opened by the person. */
  function fitBody(card) {
    const tall = card.body.scrollHeight > COLLAPSE_ABOVE_PX;
    const collapsed = tall && !card.expanded;
    card.body.classList.toggle("collapsed", collapsed);
    card.more.hidden = !tall;
    card.more.textContent = collapsed ? "Show more" : "Show less";
    card.more.setAttribute("aria-expanded", collapsed ? "false" : "true");
  }

  function nearBottom() {
    return el.scroll.scrollHeight - el.scroll.scrollTop - el.scroll.clientHeight < NEAR_BOTTOM_PX;
  }

  function scrollToEnd() {
    el.scroll.scrollTop = el.scroll.scrollHeight;
    el.jump.hidden = true;
  }

  // ----- One message -----------------------------------------------------

  function buildCard(view, card) {
    const message = card.message;
    const me = getMe();
    const mine = message.by.id === me.id;
    const deleted = Boolean(message.deleted_at);
    const kind = kindName(message.by.kind);
    card.body = null;
    card.more = null;
    const classes = ["message", `from-${kind}`];
    if (message.id === message.thread_id) {
      classes.push("root");
    }
    if (deleted) {
      classes.push("deleted");
    }

    const node = h(
      "article",
      {
        class: classes.join(" "),
        tabindex: "-1",
        "aria-label": `Message from ${message.by.handle}, ${kind}`,
        on: {
          keydown: (event) => {
            if (event.key === "Escape" && card.mode) {
              event.stopPropagation();
              setMode(view, card, null, `${message.id} ${card.mode}`);
            }
          },
        },
      },
      h("span", { class: "avatar", "aria-hidden": "true", text: (Array.from(message.by.handle)[0] || "?").toUpperCase() }),
      h(
        "header",
        { class: "message-head" },
        dotFor(message.by.id),
        h("span", { class: "handle", text: message.by.handle }),
        kindBadge(message.by.kind),
        mine && h("span", { class: "you", text: "you" }),
        timeElement(message.created_at, "clock"),
        message.edited_at &&
          !deleted &&
          h("span", { class: "edited" }, "edited ", timeElement(message.edited_at, "clock")),
      ),
    );

    if (deleted) {
      node.append(
        h("p", { class: "tombstone" }, "This message was deleted ", timeElement(message.deleted_at, "clock"), "."),
      );
      return node;
    }
    if (card.mode === "edit") {
      node.append(editForm(view, card));
      return node;
    }

    if (message.task) {
      node.append(taskPanel(view, card, me));
    }
    const body = h("div", { class: "body" });
    if (typeof message.html === "string") {
      insertSanitisedMessageHtml(body, message.html);
      finishBody(body, me);
    } else {
      body.classList.add("plain");
      body.textContent = message.text;
    }
    const more = h("button", {
      type: "button",
      class: "show-more",
      hidden: true,
      dataset: { fk: `${message.id} more` },
      on: {
        click: () => {
          card.expanded = !card.expanded;
          fitBody(card);
          if (!card.expanded) {
            card.node.scrollIntoView({ block: "nearest" });
          }
        },
      },
    });
    card.body = body;
    card.more = more;
    bodyCards.set(body, card);
    bodySizes.observe(body);
    node.append(body, more, chips(view, card, me));
    if (card.mode === "react") {
      node.append(reactionPicker(view, card, me));
    } else if (card.mode === "label") {
      node.append(labelForm(view, card));
    } else if (card.mode === "delete") {
      node.append(deleteConfirmation(view, card));
    } else if (card.mode?.startsWith("task-")) {
      node.append(taskForm(view, card, card.mode.slice("task-".length)));
    }
    if (card.error) {
      const box = h("div", { class: "error", role: "alert" });
      showError(box, card.error);
      node.append(box);
    }
    node.append(actions(view, card, mine));
    return node;
  }

  /**
   * What the board keeps about a task: its state, who created it, who it is
   * kept for, who holds it and until when. The reason and the result are
   * text from an agent, shown as plain text. Below them, what the person may
   * do with it and whether this tab holds it.
   */
  function taskPanel(view, card, me) {
    const task = card.message.task;
    const { trust } = view.thread;
    const facts = h("dl", { class: "task-facts" });
    const fact = (term, ...value) => {
      const pair = [h("dt", { text: term }), h("dd", null, ...value)];
      facts.append(...pair);
      return pair;
    };
    fact("Created by", task.creator.handle);
    if (task.assignee) {
      fact("Kept for", task.assignee);
    }
    if (task.holder) {
      fact(
        "Held by",
        task.holder.handle,
        task.lease_until && h("span", { class: "task-lease" }, " until ", timeElement(task.lease_until, "clock")),
      );
    }
    const needs = task.needs || [];
    if (needs.length > 0) {
      fact("Needs", `${needs.length} ${needs.length === 1 ? "task" : "tasks"}`);
    }
    if (task.not_before) {
      for (const element of fact("Not before", timeElement(task.not_before, "clock"))) {
        until(task.not_before, element);
      }
    }
    if (task.max_attempts) {
      fact("Attempts", `${task.attempts || 0} of ${task.max_attempts} used`);
    } else if (task.attempts > 0) {
      fact("Attempts", `${task.attempts} ended by the lease running out`);
    }
    const requires = task.requires || [];
    if (requires.length > 0) {
      fact("Requires", requires.map((skill) => skill.replace(/:owner$/, "")).join(", "));
    }
    const prefers = task.prefers || [];
    if (prefers.length > 0) {
      fact("Prefers", prefers.join(", "));
    }
    if (task.block_kind) {
      fact("Kind", task.block_kind);
    }
    if (task.reason) {
      fact("Reason", task.reason);
    }
    if (task.result) {
      fact("Result", task.result);
    }
    fact("Changed", task.changed_by.handle, " ", timeElement(task.changed_at, "clock"));
    if (trust && trust.brief_edited) {
      fact("Brief", "edited after it became a task");
    }
    return h(
      "section",
      { class: `task-panel task-${task.state}`, "aria-label": `Task, ${task.state}` },
      h("div", { class: "task-head" }, taskBadge(task.state), h("span", { class: "task-epoch", text: `claim ${task.epoch}` })),
      facts,
      ...taskControls(view, card, me),
    );
  }

  function taskControls(view, card, me) {
    const { id, task } = card.message;
    const held = task.state === "claimed" && Boolean(claims.get(view.board, id, task.epoch));
    card.intake = isIntake(view.thread.root.channel);
    const actions = allowedActions({ task, me, verbs: view.verbs, held, intake: card.intake });
    let note = null;
    if (claims.isLost(view.board, id)) {
      note = CLAIM_ENDED;
    } else if (held) {
      note = "You hold this task. Keep this tab open: it renews the claim.";
    } else if (task.state === "claimed" && task.holder?.id === me.id && !card.busy) {
      note =
        "You claimed this task, but this tab does not have the claim. " +
        "Finish it where you claimed it, or wait for the lease to end.";
    }
    const warnings = (held && card.warnings) || [];
    const row =
      actions.length > 0 &&
      h(
        "div",
        { class: "task-actions", role: "group", "aria-label": "Task actions" },
        actions.map((action, index) => {
          const mode = `task-${action}`;
          const opens = Object.hasOwn(TASK_FORMS, action);
          return h("button", {
            type: "button",
            class: index === 0 ? "primary" : null,
            disabled: card.busy || card.form?.sending,
            "aria-expanded": opens ? String(card.mode === mode) : null,
            dataset: { fk: `${id} ${mode}` },
            text: ACTION_LABELS[action],
            on: {
              click: () => {
                if (!opens) {
                  actAtOnce(view, card, action);
                } else if (card.mode === mode) {
                  setMode(view, card, null, `${id} ${mode}`);
                } else {
                  setMode(view, card, mode, `${id} ${mode} first`);
                  // The form opens under the brief, which can be long.
                  card.node.querySelector(".task-form").scrollIntoView({ block: "nearest" });
                }
              },
            },
          });
        }),
      );
    return [
      note && h("p", { class: "task-note", text: note }),
      ...warnings.map((warning) =>
        h("p", { class: "task-note", text: [warning.message, warning.next].filter(Boolean).join(" ") }),
      ),
      row,
    ].filter(Boolean);
  }

  /** Disables whatever would close the form or act on the card while something is sent. */
  function lock(card, locked) {
    for (const button of card.node.querySelectorAll(
      ".task-actions button, .task-dismiss, .actions button[aria-expanded], .chips button",
    )) {
      button.disabled = locked;
    }
  }

  /** Says in the app's notice what was not done, for when the card cannot. */
  function tellNotDone(actor, message, action, error, detail) {
    // The brief is for whoever asked, not for someone who has signed in since.
    if (getMe().id !== actor) {
      return;
    }
    const outcome = error.transient ? "was not confirmed" : "was not done";
    notify({
      message: `${ACTION_LABELS[action]} ${outcome} on the task “${snippet(message.text)}”. ${detail}`,
      next: error.next,
    });
  }

  /** Claim and Release, which take no text. */
  function actAtOnce(view, card, action) {
    const { id } = card.message;
    const as = getMe().id;
    card.busy = true;
    lock(card, true);
    const write = async () => {
      try {
        if (action === "claim") {
          card.warnings = (await claims.claim(view.board, id)).warnings;
        } else {
          await claims.settle(view.board, id, (proof) => api.taskAction(view.board, id, action, proof, as));
        }
      } catch (error) {
        if (VERBS_MAY_HAVE_CHANGED.includes(error.code)) {
          loadVerbs(view);
        }
        if (current !== view) {
          tellNotDone(as, card.message, action, error, error.message);
        }
        throw error;
      } finally {
        card.busy = false;
      }
    };
    const next = action === "claim" ? "complete" : "claim";
    return act(view, card, write, [`${id} task-${next}`, `${id} task-${action}`]);
  }

  function taskForm(view, card, action) {
    const spec = TASK_FORMS[action];
    const { id } = card.message;
    // Kept on the card, so that a redraw under an open form loses nothing.
    card.form ??= {
      as: getMe().id,
      seen: taskSeen(card.message),
      text: "",
      problem: null,
      postedText: null,
      sending: false,
    };
    const form = card.form;
    const first = `${id} task-${action} first`;
    const textarea =
      (!spec.reply || hasVerb(view.verbs, "post")) &&
      h("textarea", { rows: "3", required: spec.required, dataset: { fk: first } });
    const submitButton = h("button", {
      type: "submit",
      class: spec.danger ? "danger" : "primary",
      disabled: form.sending,
      dataset: { fk: textarea ? `${id} task-${action} submit` : first },
    });
    const label = () => {
      submitButton.textContent = spec.submitWithText && form.text.trim() ? spec.submitWithText : spec.submit;
    };
    if (textarea) {
      textarea.value = form.text;
      textarea.addEventListener("input", () => {
        form.text = textarea.value;
        label();
      });
    }
    label();
    const dismiss = cancelButton(view, card, null, spec.dismiss);
    dismiss.classList.add("task-dismiss");
    dismiss.disabled = form.sending;
    const errorBox = h("div", { class: "error", role: "alert", hidden: true });
    if (form.problem) {
      showError(errorBox, form.problem);
    }
    const isOpen = () => current === view && card.form === form;

    // The thread is read for the form's own view, which may have been left.
    async function checkUnchanged() {
      if (!spec.guarded) {
        return;
      }
      const thread = await api.getThread(view.board, id);
      if (taskSeen(thread.root) !== form.seen) {
        throw new TaskMoved(thread);
      }
    }

    const change = (text, proof) =>
      api.taskAction(view.board, id, action, { ...proof, ...spec.body?.(text) }, form.as);

    const keysFor = JSON.stringify([view.board, id, form.as]);

    function replyKey(text) {
      const keys = replyKeys.get(keysFor) ?? new Map();
      replyKeys.set(keysFor, keys);
      if (!keys.has(text)) {
        keys.set(text, newIdempotencyKey());
      }
      return keys.get(text);
    }

    async function replyAndChange(text, proof) {
      await checkUnchanged();
      if (spec.reply && text.trim() && form.postedText !== text) {
        await api.postMessage(view.board, { thread_id: id }, text, replyKey(text), form.as);
        form.postedText = text;
        await checkUnchanged();
      }
      await change(text, proof);
    }

    /** Does what was pressed, with the claim marked as settling from the start. */
    async function carryOut(text) {
      if (claims.peek(view.board, id)) {
        await claims.settle(view.board, id, (proof) => replyAndChange(text, spec.held ? proof : {}));
      } else if (spec.held) {
        await checkUnchanged();
        await claims.settle(view.board, id, (proof) => change(text, proof));
      } else {
        await replyAndChange(text, {});
      }
    }

    function failed(error, text) {
      const moved = error instanceof TaskMoved;
      const replied = form.postedText === text;
      if (VERBS_MAY_HAVE_CHANGED.includes(error.code)) {
        loadVerbs(view);
      }
      if (!isOpen()) {
        const why = moved ? "It changed in the meantime: open it to see the newer version." : error.message;
        tellNotDone(form.as, card.message, action, error, replied ? `Your reply was posted. ${why}` : why);
        return;
      }
      form.sending = false;
      if (moved) {
        form.seen = taskSeen(error.thread.root);
        form.problem = replied ? REPLIED_THEN_CHANGED : TASK_CHANGED;
        view.thread = error.thread;
        draw(view, false);
        redraw(view, card);
        focusIn(card, [first]);
        return;
      }
      const outcome = error.transient ? "the board did not confirm the change." : "the task is unchanged.";
      form.problem = replied
        ? { message: `Your reply was posted, but ${outcome} ${error.message}`, next: error.next }
        : error;
      lock(card, false);
      submitButton.disabled = false;
      showError(errorBox, form.problem);
    }

    async function submit() {
      if (form.sending) {
        return;
      }
      const text = textarea ? textarea.value : "";
      if (spec.required && !text.trim()) {
        textarea.focus();
        return;
      }
      form.sending = true;
      form.problem = null;
      submitButton.disabled = true;
      lock(card, true);
      clearError(errorBox);
      try {
        await carryOut(text);
      } catch (error) {
        failed(error, text);
        // A claim the task no longer shows was not checked while it was settling.
        if (current === view) {
          followTask(view);
        }
        return;
      }
      replyKeys.delete(keysFor);
      if (isOpen()) {
        await act(view, card, async () => {}, [`${id} task-${action}`]);
      } else {
        await refresh().catch(() => {});
      }
    }

    return h(
      "form",
      {
        class: "inline-form task-form",
        "aria-label": spec.title,
        on: {
          submit: (event) => {
            event.preventDefault();
            submit();
          },
          keydown: (event) => {
            if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
              event.preventDefault();
              submit();
            }
          },
        },
      },
      spec.warning && h("p", { text: spec.warning }),
      textarea && h("label", null, spec.field, textarea),
      errorBox,
      h("div", { class: "inline-row end" }, dismiss, submitButton),
    );
  }

  /** Touches up rendered Markdown through the DOM, never by rewriting HTML. */
  function finishBody(body, me) {
    for (const link of body.querySelectorAll("a[href]")) {
      link.target = "_blank";
    }
    // A mention addresses this person when it names their principal, or
    // their principal and the profile they act under.
    const mine = [`@${principalHandle(me)}`.toLowerCase(), `@${me.handle}`.toLowerCase()];
    for (const mention of body.querySelectorAll("span.mention")) {
      if (mine.includes(mention.textContent.toLowerCase())) {
        mention.classList.add("mention-me");
      }
    }
  }

  /** Labels and reactions, in one wrapping row. */
  function chips(view, card, me) {
    const message = card.message;
    const row = h("div", { class: "chips" });
    for (const [key, value] of Object.entries(message.labels || {})) {
      // The task panel shows the state; the board keeps its own labels.
      if (key === TASK_LABEL) {
        continue;
      }
      if (key.startsWith("board.")) {
        row.append(h("span", { class: "label" }, h("span", { class: "label-text", text: `${key}=${value}` })));
        continue;
      }
      row.append(
        h(
          "span",
          { class: "label" },
          h("span", { class: "label-text", text: `${key}=${value}` }),
          h("button", {
            type: "button",
            class: "label-remove",
            "aria-label": `Remove label ${key}`,
            title: "Remove label",
            dataset: { fk: `${message.id} unlabel ${key}` },
            text: "×",
            on: { click: () => act(view, card, () => api.clearLabel(view.board, message.id, key), [`${message.id} label`]) },
          }),
        ),
      );
    }
    const myHandle = principalHandle(me);
    for (const reaction of message.reactions || []) {
      const given = reaction.by.includes(myHandle);
      const who = reaction.by.join(", ");
      row.append(
        h(
          "button",
          {
            type: "button",
            class: "reaction",
            "aria-pressed": given ? "true" : "false",
            "aria-label": `${reaction.name}, ${reaction.by.length}, from ${who}. ${given ? "Remove yours" : "Add yours"}`,
            title: `${reaction.name}: ${who}`,
            dataset: { fk: `${message.id} reaction ${reaction.name}` },
            on: { click: () => toggleReaction(view, card, reaction.name, given) },
          },
          h("span", { class: "reaction-char", text: reactionText(reaction.name) }),
          h("span", { class: "reaction-count", text: String(reaction.by.length) }),
          h("span", { class: "reaction-who", text: who }),
        ),
      );
    }
    row.hidden = row.childElementCount === 0;
    return row;
  }

  function actions(view, card, mine) {
    const message = card.message;
    const toggle = (mode, label) =>
      h("button", {
        type: "button",
        "aria-expanded": card.mode === mode ? "true" : "false",
        dataset: { fk: `${message.id} ${mode}` },
        text: label,
        on: {
          click: () => {
            const opening = card.mode !== mode;
            setMode(view, card, opening ? mode : null, opening ? `${message.id} ${mode} first` : `${message.id} ${mode}`);
          },
        },
      });
    return h(
      "div",
      { class: "actions" },
      toggle("react", "React"),
      toggle("label", "Label"),
      h("button", {
        type: "button",
        dataset: { fk: `${message.id} mention` },
        text: "Mention",
        title: `Put @${message.by.handle} in your reply`,
        on: { click: () => insertMention(message.by.handle) },
      }),
      mine && toggle("edit", "Edit"),
      mine && toggle("delete", "Delete"),
    );
  }

  /** Opens or closes a card's inline form and moves focus to `focus`. */
  function setMode(view, card, mode, focus) {
    // A form being sent stays until it is answered.
    if (card.form?.sending) {
      return;
    }
    card.mode = mode;
    card.form = null;
    card.error = null;
    redraw(view, card);
    focusIn(card, [focus]);
  }

  /**
   * Focuses the first of `keys` that the card still has, and the card
   * itself when it has none, so a control that removed itself (a deleted
   * message's buttons, the last reaction of its name) does not drop
   * keyboard focus to the top of the page.
   */
  function focusIn(card, keys) {
    if (!keys.some((key) => focusKey(card.node, key))) {
      card.node.focus({ preventScroll: true });
    }
  }

  /**
   * Runs one write on a message, then reloads the thread so the card shows
   * what the board now holds, or the error. `focus` lists where keyboard
   * focus should land afterwards, in order of preference.
   */
  async function act(view, card, write, focus) {
    try {
      await write();
      card.error = null;
    } catch (error) {
      card.error = error.code === "revision_conflict" ? CONFLICT_ON_DELETE : error;
    }
    card.mode = null;
    card.form = null;
    await refresh().catch(() => {});
    if (current === view) {
      redraw(view, card);
      focusIn(card, focus);
    }
  }

  // ----- Reactions and labels --------------------------------------------

  function toggleReaction(view, card, name, given) {
    const write = given ? api.removeReaction : api.addReaction;
    return act(view, card, () => write(view.board, card.message.id, name), [
      `${card.message.id} reaction ${name}`,
      `${card.message.id} react`,
    ]);
  }

  function reactionPicker(view, card, me) {
    const message = card.message;
    const myHandle = principalHandle(me);
    const given = new Set(
      (message.reactions || []).filter((reaction) => reaction.by.includes(myHandle)).map((reaction) => reaction.name),
    );
    return h(
      "div",
      { class: "picker", role: "group", "aria-label": "Add a reaction" },
      OFFERED_REACTIONS.map((name, index) =>
        h("button", {
          type: "button",
          class: "reaction",
          "aria-pressed": given.has(name) ? "true" : "false",
          "aria-label": given.has(name) ? `Remove your ${name}` : `React with ${name}`,
          title: name,
          dataset: { fk: index === 0 ? `${message.id} react first` : `${message.id} pick ${name}` },
          text: reactionText(name),
          on: { click: () => toggleReaction(view, card, name, given.has(name)) },
        }),
      ),
    );
  }

  function labelForm(view, card) {
    const message = card.message;
    const input = h("input", {
      type: "text",
      required: true,
      autocomplete: "off",
      autocapitalize: "none",
      spellcheck: "false",
      placeholder: "key=value",
      "aria-label": "New label, as key=value",
      dataset: { fk: `${message.id} label first` },
    });
    const errorBox = h("div", { class: "error", role: "alert", hidden: true });
    const add = h("button", { type: "submit", class: "primary", text: "Add label" });
    return h(
      "form",
      {
        class: "inline-form",
        "aria-label": "Add a label",
        on: {
          submit: async (event) => {
            event.preventDefault();
            const text = input.value.trim();
            const split = text.indexOf("=");
            if (split < 1 || split === text.length - 1) {
              showError(errorBox, BAD_LABEL);
              return;
            }
            add.disabled = true;
            try {
              await api.setLabel(view.board, message.id, text.slice(0, split), text.slice(split + 1));
            } catch (error) {
              add.disabled = false;
              showError(errorBox, error);
              return;
            }
            await act(view, card, async () => {}, [`${message.id} label`]);
          },
        },
      },
      h("div", { class: "inline-row" }, input, add, cancelButton(view, card)),
      errorBox,
    );
  }

  function cancelButton(view, card, key, text = "Cancel") {
    return h("button", {
      type: "button",
      text,
      dataset: key ? { fk: key } : {},
      on: { click: () => setMode(view, card, null, `${card.message.id} ${card.mode}`) },
    });
  }

  // ----- Edit and delete -------------------------------------------------

  function editForm(view, card) {
    const message = card.message;
    const textarea = h("textarea", {
      rows: "4",
      required: true,
      "aria-label": "Edit your message",
      dataset: { fk: `${message.id} edit first` },
    });
    textarea.value = message.text;
    const errorBox = h("div", { class: "error", role: "alert", hidden: true });
    const save = h("button", { type: "submit", class: "primary", text: "Save" });
    // The revision the person has seen. A live update while the form is
    // open does not move it, so a save cannot silently replace a change
    // they were never shown.
    let seenRevision = message.revision;

    async function submit() {
      if (!textarea.value.trim()) {
        textarea.focus();
        return;
      }
      save.disabled = true;
      try {
        await api.editMessage(view.board, message.id, textarea.value, seenRevision);
      } catch (error) {
        save.disabled = false;
        if (error.code !== "revision_conflict" && error.code !== "message_deleted") {
          showError(errorBox, error);
          return;
        }
        await refresh().catch(() => {});
        if (current !== view) {
          return;
        }
        if (card.message.deleted_at) {
          setMode(view, card, null, null);
        } else {
          // They have now been told, so saving again replaces that version.
          seenRevision = card.message.revision;
          showError(errorBox, CONFLICT_ON_EDIT);
        }
        return;
      }
      await act(view, card, async () => {}, [`${message.id} edit`]);
    }

    return h(
      "form",
      {
        class: "inline-form",
        "aria-label": "Edit your message",
        on: {
          submit: (event) => {
            event.preventDefault();
            submit();
          },
          keydown: (event) => {
            if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
              event.preventDefault();
              submit();
            }
          },
        },
      },
      textarea,
      errorBox,
      h("div", { class: "inline-row end" }, cancelButton(view, card), save),
    );
  }

  function deleteConfirmation(view, card) {
    const message = card.message;
    return h(
      "div",
      { class: "confirm", role: "group", "aria-label": "Confirm deleting this message" },
      h("p", { text: "Delete this message? Its text is removed from the board for everyone and cannot be restored." }),
      h(
        "div",
        { class: "inline-row end" },
        cancelButton(view, card, `${message.id} delete first`),
        h("button", {
          type: "button",
          class: "danger",
          text: "Delete message",
          on: {
            click: () =>
              act(
                view,
                card,
                // The revision that was on screen when Delete was pressed.
                () => api.deleteMessage(view.board, message.id, message.revision),
                [`${message.id} delete`],
              ),
          },
        }),
      ),
    );
  }

  // ----- Mentions and the reply box --------------------------------------

  /** Puts `@handle` at the caret of the reply box. */
  function insertMention(handle) {
    const box = el.replyText;
    const before = box.value.slice(0, box.selectionStart);
    const after = box.value.slice(box.selectionEnd);
    const gap = before && !/\s$/.test(before) ? " " : "";
    const inserted = `${before}${gap}@${handle} `;
    box.value = inserted + after;
    box.setSelectionRange(inserted.length, inserted.length);
    box.focus();
  }

  /** One button per recent participant, to mention them without typing. */
  function drawMentionRow(view, me) {
    const handles = [];
    const actors = [];
    const messages = [view.thread.root, ...view.thread.replies];
    for (let index = messages.length - 1; index >= 0 && handles.length < MAX_MENTION_CHIPS; index -= 1) {
      const by = messages[index].by;
      if (by.id !== me.id && !handles.includes(by.handle)) {
        handles.push(by.handle);
        actors.push(by.id);
      }
    }
    const signature = handles.join("\n");
    if (signature === view.participants) {
      return;
    }
    view.participants = signature;
    keepFocus(el.mentionRow, () => {
      el.mentionRow.replaceChildren(
        h("span", { class: "hint", text: "Mention" }),
        ...handles.map((handle, index) =>
          h(
            "button",
            {
              type: "button",
              class: "mention-chip",
              dataset: { fk: `chip ${handle}` },
              on: { click: () => insertMention(handle) },
            },
            dotFor(actors[index]),
            `@${handle}`,
          ),
        ),
      );
    });
    el.mentionRow.hidden = handles.length === 0;
  }

  bindSendForm({
    form: el.replyForm,
    errorBox: el.replyError,
    values: () => {
      if (!current || !current.thread || !el.replyText.value.trim()) {
        el.replyText.focus();
        return null;
      }
      return { board: current.board, thread_id: current.thread.root.id, text: el.replyText.value };
    },
    send: async (reply, key) => {
      const view = current;
      await api.postMessage(reply.board, { thread_id: reply.thread_id }, reply.text, key);
      if (current !== view) {
        return;
      }
      el.replyText.value = "";
      await refresh().catch(() => {});
      scrollToEnd();
    },
  });

  document.addEventListener("visibilitychange", () => {
    if (!document.hidden && current?.thread?.root.task) {
      loadVerbs(current);
    }
  });

  el.jump.addEventListener("click", () => {
    scrollToEnd();
    el.scroll.focus();
  });
  el.scroll.addEventListener("scroll", () => {
    if (nearBottom()) {
      el.jump.hidden = true;
    }
  });

  return { open, close, reset, refresh, showing, claimChanged, channelsChanged, dropTaskForms };
}
