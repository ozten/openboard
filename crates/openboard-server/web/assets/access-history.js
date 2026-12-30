// The history of the grants, below them in the Access view.

import { patternTitle, presetName, verbsText, whoText } from "./access-groups.js";
import * as api from "./api.js";
import { h, setText, timeElement } from "./dom.js";

/** How many pages a refresh follows to reach what is already shown. */
const CATCH_UP_PAGES = 5;

export function canText(verbs) {
  const preset = presetName(verbs);
  return preset === "Custom" ? `Custom (${verbsText(verbs)})` : preset;
}

/** One entry as a sentence. `date` words the moment a grant ends. */
export function entryText({ action, by, grant, before }, date) {
  const actor = by === "operator" ? "The operator" : by;
  const who = whoText(grant.grantee);
  const where = grant.pattern === "*" ? "on the whole board" : `in ${patternTitle(grant.pattern)}`;
  if (action === "removed") {
    return `${actor} removed access for ${who} ${where} (${canText(grant.verbs)}).`;
  }
  if (action === "added") {
    const until = grant.expires_at ? `, until ${date(grant.expires_at)}` : "";
    return `${actor} gave ${who} ${canText(grant.verbs)} ${where}${until}.`;
  }
  const changes = [];
  if (canText(before.verbs) !== canText(grant.verbs)) {
    changes.push(`${canText(before.verbs)} to ${canText(grant.verbs)}`);
  }
  if (before.expires_at !== grant.expires_at) {
    changes.push(grant.expires_at ? `now until ${date(grant.expires_at)}` : "now without an end date");
  }
  return `${actor} changed access for ${who} ${where}: ${changes.join("; ") || "nothing is different"}.`;
}

/**
 * The entries to show once `fetched`, the newest ones, have been read over
 * `shown`. `cursor` continues after `shown` and `next` after `fetched`.
 */
export function merged(shown, cursor, fetched, next) {
  const at = new Map(shown.map((entry, index) => [entry.id, index]));
  const overlap = fetched.findLast((entry) => at.has(entry.id));
  if (!next || !overlap) {
    return { entries: fetched, cursor: next || null };
  }
  const older = shown.slice(at.get(overlap.id) + 1);
  return { entries: [...fetched, ...older], cursor: older.length > 0 ? cursor : next };
}

const clock = (iso) => timeElement(iso, "clock").textContent;

export function createHistory({ getBoard }) {
  const byId = (id) => document.getElementById(id);
  const el = {
    toggle: byId("access-history-toggle"),
    body: byId("access-history-body"),
    status: byId("access-history-status"),
    list: byId("access-history-list"),
    more: byId("access-history-more"),
  };
  let visit = 0;
  let open = false;
  let entries = null;
  let cursor = null;
  let failed = null;
  let mine = null;
  let queue = Promise.resolve();

  function item(entry) {
    return h(
      "li",
      { dataset: { id: entry.id }, tabindex: "-1" },
      h("span", { text: entryText(entry, clock) }),
      " ",
      h("span", { class: "hint" }, timeElement(entry.at, "relative")),
    );
  }

  /** Changes only what differs, so that the page stays where it is. */
  function render() {
    el.toggle.setAttribute("aria-expanded", String(open));
    setText(el.toggle, open ? "Hide history" : "Show history");
    el.body.hidden = !open;
    let status = "";
    if (failed) {
      status = `The history could not be loaded. ${failed.message}`;
    } else if (!entries) {
      status = "Loading history…";
    } else if (entries.length === 0) {
      status = "No changes to the grants you manage are recorded.";
    }
    setText(el.status, status);
    const have = new Map([...el.list.children].map((node) => [node.dataset.id, node]));
    let next = el.list.firstElementChild;
    for (const entry of entries || []) {
      const node = have.get(entry.id);
      have.delete(entry.id);
      if (node && node === next) {
        next = next.nextElementSibling;
      } else {
        el.list.insertBefore(node || item(entry), next);
      }
    }
    have.forEach((node) => node.remove());
    el.more.hidden = !cursor;
  }

  /** Reads run one after another, each on what the last one left. */
  function read(work) {
    const current = visit;
    queue = queue.then(async () => {
      if (current !== visit || !open) {
        return;
      }
      try {
        await work(() => current === visit);
      } catch (error) {
        if (current === visit) {
          failed = error;
        }
      }
      if (current === visit) {
        render();
      }
    });
  }

  function newest() {
    read(async (still) => {
      const board = getBoard();
      const known = new Set((entries || []).map((entry) => entry.id));
      let page = await api.listHistory(board);
      const fetched = [...page.entries];
      for (let pages = 1; pages < CATCH_UP_PAGES && known.size > 0 && page.next_cursor; pages += 1) {
        if (page.entries.some((entry) => known.has(entry.id))) {
          break;
        }
        page = await api.listHistory(board, page.next_cursor);
        fetched.push(...page.entries);
      }
      if (still()) {
        failed = null;
        ({ entries, cursor } = merged(entries || [], cursor, fetched, page.next_cursor));
      }
    });
  }

  function older() {
    read(async (still) => {
      if (!cursor) {
        return;
      }
      let page;
      try {
        page = await api.listHistory(getBoard(), cursor);
      } catch (error) {
        if (error.code === "invalid_cursor" && still()) {
          // Where it stopped is no longer the caller's to see: start over.
          forget();
          newest();
          return;
        }
        throw error;
      }
      if (!still()) {
        return;
      }
      const held = document.activeElement === el.more;
      failed = null;
      entries = [...entries, ...page.entries];
      cursor = page.next_cursor || null;
      render();
      if (held && !cursor && page.entries.length > 0) {
        el.list.querySelector(`[data-id="${CSS.escape(page.entries[0].id)}"]`).focus();
      }
    });
  }

  function forget() {
    visit += 1;
    entries = null;
    cursor = null;
    failed = null;
  }

  el.toggle.addEventListener("click", () => {
    open = !open;
    forget();
    render();
    if (open) {
      newest();
    }
  });
  el.more.addEventListener("click", older);

  return {
    /**
     * Reads the newest entries again while open. `own` stands for the
     * caller's own grants: once they differ, what was shown may no longer
     * be theirs to see, and only the newest are kept.
     */
    refresh(own) {
      if (mine !== null && mine !== own) {
        forget();
      }
      mine = own;
      if (open) {
        newest();
      }
    },
    reset() {
      open = false;
      mine = null;
      forget();
      render();
    },
  };
}
