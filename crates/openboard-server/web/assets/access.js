import { createGrantEditor, grantKey } from "./access-edit.js";
import { createHistory } from "./access-history.js";
import { createInvites } from "./access-invites.js";
import { GROUP_OF, groupGrants, managesBoard, patternTitle, presetName, slashText, verbsText, verdictText, whoText } from "./access-groups.js";
import * as api from "./api.js";
import { h, keepFocus, timeElement } from "./dom.js";
import { bindSendForm, clearError } from "./forms.js";

const NOTHING_TO_MANAGE = ["forbidden", "invalid_grant", "not_found"];

export function createAccessView({ getBoard, getSession, getChannels, getRoster, onStale, onSaved }) {
  const byId = (id) => document.getElementById(id);
  const el = {
    link: byId("access-link"),
    status: byId("access-status"),
    content: byId("access-content"),
    note: byId("access-note"),
    list: byId("access-groups"),
    form: byId("access-check"),
    who: byId("access-who"),
    channel: byId("access-channel"),
    names: byId("access-names"),
    channels: byId("access-channels"),
    error: byId("access-error"),
    answer: byId("access-answer"),
  };
  let grants = null;
  let failed = false;
  let agents = [];
  let latest = 0;
  let checked = 0;
  const history = createHistory({ getBoard });
  const reload = () =>
    refresh().then(
      () => true,
      () => {
        onStale();
        return false;
      },
    );
  const invites = createInvites({ getBoard, reload, onStale, onOffer: () => editor.invitesRead() });
  const editor = createGrantEditor({
    invites,
    getBoard,
    getGrants: () => grants || [],
    getNames: names,
    reload,
    redraw: () => render(),
    onSaved,
  });

  function clearAnswer() {
    checked += 1;
    el.answer.replaceChildren();
    clearError(el.error);
  }

  function reset() {
    latest += 1;
    grants = null;
    failed = false;
    agents = [];
    el.form.reset();
    el.names.replaceChildren();
    el.channels.replaceChildren();
    clearAnswer();
    editor.reset();
    invites.reset();
    history.reset();
    render();
  }

  function leave() {
    editor.reset();
    invites.leave();
    render();
  }

  async function refresh() {
    latest += 1;
    const read = latest;
    const board = getBoard();
    let listed = [];
    if (getSession()?.mode === "network") {
      try {
        listed = (await api.listGrants(board)).grants;
      } catch (error) {
        if (read !== latest) {
          return;
        }
        if (!NOTHING_TO_MANAGE.includes(error.code)) {
          failed = true;
          render();
          throw error;
        }
      }
    }
    if (read !== latest) {
      return;
    }
    failed = false;
    const changed = JSON.stringify(listed) !== JSON.stringify(grants);
    if (changed) {
      el.answer.replaceChildren();
      grants = listed;
    }
    editor.listRead(changed);
    if (changed) {
      render();
    }
    if (managesBoard(listed, getSession()?.actor)) {
      invites.read().catch(onStale);
    } else {
      invites.clear();
    }
    if (listed.length === 0) {
      history.reset();
    } else {
      history.refresh(JSON.stringify(ownGrants(listed)));
      refreshAgents(read, board);
    }
  }

  function ownGrants(listed) {
    const { handle, kind } = getSession().actor;
    return listed.filter((grant) => grant.grantee === handle || grant.grantee === GROUP_OF[kind]);
  }

  async function refreshAgents(read, board) {
    let answer;
    try {
      answer = await api.listBoardAgents(board);
    } catch {
      return;
    }
    if (read === latest) {
      agents = answer.agents.filter((agent) => agent.kind === "standalone").map((agent) => agent.handle);
      suggest();
    }
  }

  function names() {
    const known = new Set([
      ...(grants || []).map((grant) => grant.grantee).filter((grantee) => whoText(grantee) === grantee),
      ...getRoster().map((principal) => principal.handle),
      ...agents,
    ]);
    return [...known].filter((name) => !name.includes("/")).sort();
  }

  function suggest() {
    fill(el.names, names());
    fill(
      el.channels,
      getChannels().map((channel) => channel.path),
    );
  }

  function fill(list, values) {
    if (values.join("\n") !== [...list.options].map((option) => option.value).join("\n")) {
      list.replaceChildren(...values.map((value) => h("option", { value })));
    }
  }

  function render() {
    const manages = Boolean(grants && grants.length > 0);
    el.link.hidden = !manages;
    el.content.hidden = !manages;
    let status = "";
    if (!grants) {
      status = failed ? "The grants could not be loaded." : "Loading access…";
    } else if (!manages) {
      status = "You do not manage access on this board.";
    }
    el.status.textContent = status;
    el.status.hidden = status === "";
    el.note.hidden = !manages || managesBoard(grants, getSession().actor);
    keepFocus(el.list, () => {
      el.list.replaceChildren(...(manages ? groupGrants(grants).map(groupSection) : []));
    });
    if (manages) {
      suggest();
    }
  }

  function groupSection(group, index) {
    const id = `access-group-${index}`;
    return h(
      "section",
      { class: "access-group", "aria-labelledby": id },
      h("h3", { id, text: group.title }),
      h("ul", null, group.grants.map(grantItem)),
    );
  }

  function grantItem(grant) {
    const preset = presetName(grant.verbs);
    return h(
      "li",
      { class: grant.expired ? "access-grant expired" : "access-grant" },
      h("span", { class: "handle access-who", text: whoText(grant.grantee) }),
      h(
        "span",
        { class: "access-what" },
        h("span", { text: preset }),
        preset !== "No access" && h("span", { class: "hint", text: verbsText(grant.verbs) }),
      ),
      h(
        "span",
        { class: "hint" },
        grant.expired
          ? ["Expired ", timeElement(grant.expires_at, "clock")]
          : grant.expires_at
            ? ["Until ", timeElement(grant.expires_at, "clock")]
            : "No end date",
      ),
      h(
        "span",
        { class: "hint" },
        `Added by ${grant.created_by === "operator" ? "the operator" : grant.created_by} `,
        timeElement(grant.created_at, "relative"),
      ),
      h(
        "span",
        { class: "access-actions" },
        !grant.expired && actionButton("Change", grant, () => editor.openForm(grant)),
        actionButton("Remove", grant, () => editor.openRemoval(grant)),
      ),
      editor.removalParts(grant),
    );
  }

  function actionButton(action, grant, click) {
    return h("button", {
      type: "button",
      text: action,
      "aria-label": `${action} access for ${whoText(grant.grantee)}, ${patternTitle(grant.pattern)}`,
      dataset: { fk: grantKey(action.toLowerCase(), grant) },
      on: { click },
    });
  }

  function answerParts({ principal, channel, verbs, deciding, wider }) {
    return [
      h("p", { class: "access-verdict", text: verdictText(principal, verbs, channel) }),
      deciding.length > 0 && h("p", { class: "hint", text: "Decided by:" }),
      deciding.length > 0 && h("ul", null, deciding.map(decidingItem)),
      deciding.length === 0 && !wider && h("p", { class: "hint", text: "No grant applies there." }),
      wider &&
        h("p", {
          class: "hint",
          text:
            deciding.length === 0
              ? "Decided by grants that you do not manage."
              : "Grants that you do not manage also decide this.",
        }),
    ].filter(Boolean);
  }

  function decidingItem(grant) {
    const preset = presetName(grant.verbs);
    const verbs = preset === "No access" ? "" : ` (${verbsText(grant.verbs)})`;
    return h("li", { text: `${whoText(grant.grantee)}, ${patternTitle(grant.pattern)}: ${preset}${verbs}` });
  }

  bindSendForm({
    form: el.form,
    errorBox: el.error,
    values: () => {
      const name = el.who.value.trim();
      const channel = el.channel.value.trim();
      if (!name || !channel) {
        (name ? el.channel : el.who).focus();
        return null;
      }
      clearAnswer();
      return { board: getBoard(), name, channel };
    },
    send: async ({ board, name, channel }) => {
      const instead = slashText(name);
      if (instead) {
        el.answer.replaceChildren(h("p", { text: instead }));
        return;
      }
      const check = checked;
      let explained;
      try {
        explained = await api.explain(board, channel, name);
      } catch (error) {
        if (check !== checked) {
          return;
        }
        if (error.code === "no_authority") {
          onStale();
        }
        throw error;
      }
      if (check === checked) {
        el.answer.replaceChildren(...answerParts(explained));
      }
    },
  });
  el.form.addEventListener("focusin", suggest);

  return { refresh, render, reset, leave };
}
