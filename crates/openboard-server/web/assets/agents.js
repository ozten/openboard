// The Agents dialog: a signed-in person connects an agent of their own,
// adds a machine to one, and revokes a machine or a whole agent.
//
// A token exists in one answer and nowhere else. It is held only by the
// result view's text box, which is emptied when the dialog closes.

import * as api from "./api.js";
import { h, keepFocus, timeElement } from "./dom.js";
import { bindSendForm, clearError, showError } from "./forms.js";

const HOUR = 3600;
const DAY = 24 * HOUR;
/** The lifetimes offered, up to the longest the operator allows. */
const LIFETIMES = [HOUR, 8 * HOUR, DAY, 7 * DAY, 30 * DAY, 90 * DAY];
const DEFAULT_LIFETIME = 8 * HOUR;
/** How long a token may be offered to renew itself, under the same limit. */
const RENEWALS = [7 * DAY, 30 * DAY, 90 * DAY];
const DEFAULT_RENEWAL = 30 * DAY;
/** At most this many channels are offered as buttons. */
const MAX_SUGGESTIONS = 12;

function plural(count, unit) {
  return `${count} ${unit}${count === 1 ? "" : "s"}`;
}

function durationText(seconds) {
  if (seconds % DAY === 0) {
    return plural(seconds / DAY, "day");
  }
  if (seconds % HOUR === 0) {
    return plural(seconds / HOUR, "hour");
  }
  return seconds >= 60 ? plural(Math.floor(seconds / 60), "minute") : plural(seconds, "second");
}

/** Those of `offered` a person may choose under the operator's limit. */
function upTo(offered, max) {
  const allowed = offered.filter((seconds) => seconds < max);
  return [...allowed, max];
}

/** `value` as one word of a POSIX shell, as the CLI writes it. */
function shellQuote(value) {
  return /^[A-Za-z0-9_\-./:=@%+,]+$/.test(value) ? value : `'${value.replaceAll("'", "'\\''")}'`;
}

/** The lines `openboard agent token` prints for the agent's shell. */
function shellLines(minted, { url, fingerprint }) {
  return [
    `export BOARD_URL=${shellQuote(url)}`,
    // A pin left over from another board would refuse this one.
    fingerprint ? `export BOARD_FINGERPRINT=${shellQuote(fingerprint)}` : "unset BOARD_FINGERPRINT",
    `export BOARD_TOKEN=${shellQuote(minted.token)}`,
    `export BOARD_NAME=${shellQuote(minted.board)}`,
    `export BOARD_AS=${shellQuote(minted.credential.profile)}`,
    "unset BOARD_LOGIN",
  ].join("\n");
}

/** The channel patterns in a text box, separated by spaces or commas. */
function patternsIn(text) {
  return [...new Set(text.split(/[\s,]+/).filter(Boolean))];
}

/**
 * Whether the agent minted `token` itself. The board records the scope such
 * a token asked for, which can be wider than what it gets.
 */
function mintedByAgent(agent, token) {
  return agent.tokens.some((other) => other.credential.id === token.credential.parent);
}

/**
 * `getSession` is the signed-in session, or null. `getBoard` and
 * `getChannels` say what is on screen, for the board a new agent works on.
 */
export function createAgentsView({ getSession, getBoard, getChannels }) {
  const byId = (id) => document.getElementById(id);
  const el = {
    dialog: byId("agents"),
    title: byId("agents-title"),
    error: byId("agents-error"),
    listView: byId("agents-list-view"),
    list: byId("agents-list"),
    empty: byId("agents-empty"),
    unnamed: byId("agents-unnamed"),
    unnamedList: byId("agents-unnamed-list"),
    connect: byId("agents-connect"),
    close: byId("agents-close"),
    form: byId("agent-form"),
    name: byId("agent-name"),
    machine: byId("agent-machine"),
    board: byId("agent-board"),
    channels: byId("agent-channels"),
    suggestions: byId("agent-channel-suggestions"),
    verbs: byId("agent-verbs"),
    lifetime: byId("agent-lifetime"),
    renew: byId("agent-renew"),
    renewHint: byId("agent-renew-hint"),
    formError: byId("agent-form-error"),
    cancel: byId("agent-cancel"),
    result: byId("agent-result"),
    resultText: byId("agent-result-text"),
    lines: byId("agent-lines"),
    copy: byId("agent-copy"),
    copyStatus: byId("agent-copy-status"),
    done: byId("agent-done"),
  };
  /** The last `AgentList`, or null before it was read. */
  let listing = null;
  /** The board the form connects to. It stays the same while the form is open. */
  let board = null;
  /** The renewal the person wants, kept while the lifetime rules it out. */
  let renewal = 0;
  /** What is asking to be confirmed: an agent's or a token's ID. */
  let confirming = null;
  /** True while a token is being minted: closing now would lose it. */
  let minting = false;
  /** Goes up when the dialog closes, so that late answers are dropped. */
  let visit = 0;

  const boxes = () => [...el.verbs.querySelectorAll("input[type=checkbox]")];

  function show(view, title) {
    el.listView.hidden = view !== "list";
    el.form.hidden = view !== "form";
    el.result.hidden = view !== "result";
    el.title.textContent = title;
    clearError(el.error);
  }

  function showList() {
    el.lines.value = "";
    el.copyStatus.textContent = "";
    confirming = null;
    show("list", "Your agents");
    render();
  }

  /** Reads the agents again. Returns whether the answer is on screen. */
  async function refresh() {
    const current = visit;
    try {
      const answer = await api.listAgents();
      if (current !== visit) {
        return false;
      }
      listing = answer;
      render();
      return true;
    } catch (error) {
      if (current === visit) {
        showError(el.error, error);
      }
      return false;
    }
  }

  async function open() {
    if (el.dialog.open) {
      return;
    }
    listing = null;
    showList();
    el.dialog.showModal();
    await refresh();
  }

  /** Closes the dialog and forgets everything in it, the token first. */
  function close() {
    visit += 1;
    minting = false;
    listing = null;
    confirming = null;
    board = null;
    el.lines.value = "";
    el.copyStatus.textContent = "";
    el.form.reset();
    clearError(el.formError);
    clearError(el.error);
    el.list.replaceChildren();
    el.unnamedList.replaceChildren();
    el.unnamed.hidden = true;
    el.suggestions.replaceChildren();
    el.dialog.close();
  }

  // ----- The list --------------------------------------------------------

  function render() {
    el.connect.disabled = !listing;
    const agents = listing ? listing.agents : [];
    const unnamed = (listing && listing.unnamed_tokens) || [];
    keepFocus(el.listView, () => {
      el.list.replaceChildren(...agents.map(agentItem));
      el.unnamedList.replaceChildren(...unnamed.map((token) => tokenItem(token, { of: "the token", name: token.credential.id })));
    });
    el.unnamed.hidden = unnamed.length === 0;
    el.empty.hidden = agents.length > 0;
    el.empty.textContent = listing
      ? "You have no agents yet. An agent you connect acts for you and can never do more than you can."
      : "Loading your agents…";
  }

  function agentItem(agent) {
    return h(
      "li",
      { class: "agent-item" },
      h(
        "div",
        { class: "agent-head" },
        h("span", { class: "handle", text: agent.name }),
        h("button", {
          type: "button",
          text: "Add a machine",
          "aria-label": `Add a machine to ${agent.name}`,
          dataset: { fk: `add ${agent.id}` },
          on: { click: () => openForm(agent) },
        }),
        h("button", {
          type: "button",
          text: "Revoke agent",
          "aria-label": `Revoke the agent ${agent.name}`,
          dataset: { fk: `ask ${agent.id}` },
          on: { click: () => ask(agent.id) },
        }),
      ),
      confirming === agent.id &&
        confirmation(
          agent.id,
          `Revoke ${agent.name}? It is signed out on every machine at once. Its messages stay.`,
          "Revoke agent",
          () => api.revokeAgent(agent.id),
        ),
      agent.tokens.length === 0
        ? h("p", { class: "hint", text: "Not connected: its tokens have ended. Add a machine to connect it again." })
        : h("ul", { class: "agent-machines" }, agent.tokens.map((token) =>
            tokenItem(token, {
              of: agent.name,
              name: token.credential.machine || "Unnamed machine",
              minted: mintedByAgent(agent, token),
            }),
          )),
    );
  }

  /**
   * One live token, listed as `name`. `of` is what holds it, for the revoke
   * question, and `minted` says that the agent made it.
   */
  function tokenItem(token, { of, name, minted = false }) {
    const { credential } = token;
    const which = credential.agent_id ? `${of} on ${name}` : `${of} ${name}`;
    return h(
      "li",
      null,
      h(
        "div",
        { class: "agent-machine" },
        h("strong", { text: name }),
        minted && h("span", { class: "hint", text: "made by the agent itself" }),
        h("button", {
          type: "button",
          text: "Revoke",
          "aria-label": `Revoke ${which}`,
          dataset: { fk: `ask ${credential.id}` },
          on: { click: () => ask(credential.id) },
        }),
      ),
      h(
        "p",
        { class: "agent-scope" },
        minted ? `Asked for, on ${token.board}: ` : `${token.board}: `,
        h("code", { text: token.can.join(" ") }),
      ),
      minted &&
        h("p", { class: "hint", text: "It gets no more than the token that made it, even if it asked for more." }),
      h(
        "p",
        { class: "hint" },
        credential.renewable_until ? "Renews until " : "Ends ",
        timeElement(credential.renewable_until || credential.expires_at, "clock"),
        credential.last_used_at ? " · Last used " : " · Never used",
        credential.last_used_at && timeElement(credential.last_used_at, "relative"),
      ),
      confirming === credential.id &&
        confirmation(
          credential.id,
          `Revoke ${which}? It stops working at once.`,
          "Revoke",
          () => api.revokeToken(credential.id),
        ),
    );
  }

  function ask(id) {
    confirming = id;
    clearError(el.error);
    render();
    el.listView.querySelector(".confirm button").focus();
  }

  function confirmation(id, question, label, revoke) {
    const answered = () => {
      confirming = null;
      render();
    };
    const yes = h("button", {
      type: "button",
      class: "danger",
      text: label,
      on: {
        click: async () => {
          const current = visit;
          yes.disabled = true;
          try {
            await revoke();
          } catch (error) {
            if (current !== visit) {
              return;
            }
            // Ended meanwhile, here or elsewhere: the list will show it.
            if (error.status !== 404) {
              answered();
              showError(el.error, error);
              return;
            }
          }
          if (current === visit) {
            confirming = null;
            if (!(await refresh()) && current === visit) {
              render();
            }
            if (current === visit) {
              el.title.focus();
            }
          }
        },
      },
    });
    return h(
      "div",
      { class: "confirm", role: "group", "aria-label": "Confirm" },
      h("p", { text: question }),
      h(
        "div",
        { class: "inline-row end" },
        h("button", {
          type: "button",
          text: "Cancel",
          on: {
            click: () => {
              answered();
              for (const button of el.listView.querySelectorAll("[data-fk]")) {
                if (button.dataset.fk === `ask ${id}`) {
                  button.focus();
                }
              }
            },
          },
        }),
        yes,
      ),
    );
  }

  // ----- Connecting ------------------------------------------------------

  /** Opens the form, for a new agent or for another machine of `agent`. */
  function openForm(agent = null) {
    board = getBoard();
    el.form.reset();
    clearError(el.formError);
    el.board.textContent = board;
    el.name.value = agent ? agent.name : "";
    el.name.readOnly = Boolean(agent);
    fillLifetimes();
    fillRenewals();
    fillSuggestions();
    if (agent) {
      copyScope(agent);
    }
    show("form", agent ? `Add a machine to ${agent.name}` : "Connect an agent");
    (agent ? el.machine : el.name).focus();
  }

  function durationOption(seconds) {
    return h("option", { value: seconds, text: durationText(seconds) });
  }

  function fillLifetimes() {
    const max = listing.max_ttl_secs;
    el.lifetime.replaceChildren(...upTo(LIFETIMES, max).map(durationOption));
    el.lifetime.value = String(Math.min(DEFAULT_LIFETIME, max));
  }

  function fillRenewals() {
    const max = listing.max_ttl_secs;
    el.renew.replaceChildren(
      h("option", { value: 0, text: "Does not renew" }),
      ...upTo(RENEWALS, max).map(durationOption),
    );
    renewal = Math.min(DEFAULT_RENEWAL, max);
    offerRenewals();
  }

  /**
   * The board refuses a renewal that is not longer than the lifetime, so
   * only longer ones can be chosen.
   */
  function offerRenewals() {
    const lifetime = Number(el.lifetime.value);
    const options = [...el.renew.options].slice(1);
    for (const option of options) {
      option.disabled = Number(option.value) <= lifetime;
    }
    el.renew.disabled = options.every((option) => option.disabled);
    el.renew.value = String(renewal > lifetime ? renewal : 0);
    explainRenewal();
  }

  function explainRenewal() {
    if (el.renew.disabled) {
      el.renewHint.textContent = "A token that lasts this long cannot renew.";
    } else if (el.renew.value === "0") {
      el.renewHint.textContent = "Its token ends for good when its time is up.";
    } else {
      el.renewHint.textContent =
        "The openboard command renews the token while the agent runs. " +
        "Do not give the pasted token to other tools to use on their own: " +
        "once it has been renewed, using the old one revokes the agent's token. " +
        "A container that loses its files should not use a renewing token.";
    }
  }

  /** A button for each top-level part of the board, and one for all of it. */
  function fillSuggestions() {
    const roots = [...new Set(getChannels().map((channel) => channel.path.split("/")[0]))].sort();
    const patterns = [...roots.slice(0, MAX_SUGGESTIONS).map((root) => `${root}/`), "*"];
    el.suggestions.replaceChildren(
      ...patterns.map((pattern) =>
        h("button", {
          type: "button",
          text: pattern === "*" ? "* (every channel)" : pattern,
          on: {
            click: () => {
              const chosen = patternsIn(el.channels.value);
              el.channels.value = [...new Set([...chosen, pattern])].join(" ");
            },
          },
        }),
      ),
    );
  }

  /**
   * Starts the form from what the person last gave the agent on this board,
   * when the form can say it: the same verbs in every channel. What the agent
   * asked for in a token of its own making is not a choice of the person's.
   */
  function copyScope(agent) {
    const last = agent.tokens.filter((token) => token.board === board && !mintedByAgent(agent, token)).at(-1);
    if (!last) {
      return;
    }
    const entries = last.can.map((entry) => entry.split("="));
    const verbs = entries[0][1];
    const known = new Set(boxes().map((box) => box.value));
    if (entries.some((entry) => entry[1] !== verbs) || verbs.split(",").some((verb) => !known.has(verb))) {
      return;
    }
    el.channels.value = entries.map((entry) => entry[0]).join(" ");
    for (const box of boxes().filter((box) => !box.disabled)) {
      box.checked = verbs.split(",").includes(box.value);
    }
  }

  bindSendForm({
    form: el.form,
    errorBox: el.formError,
    values: () => {
      const name = el.name.value.trim();
      const machine = el.machine.value.trim();
      const patterns = patternsIn(el.channels.value);
      const missing = [
        [name, el.name],
        [machine, el.machine],
        [patterns.length > 0, el.channels],
      ].find(([value]) => !value);
      if (missing) {
        missing[1].focus();
        return null;
      }
      const verbs = boxes()
        .filter((box) => box.checked)
        .map((box) => box.value)
        .join(",");
      const lifetime = Number(el.lifetime.value);
      const renew = Number(el.renew.value);
      return {
        board,
        can: patterns.map((pattern) => `${pattern}=${verbs}`),
        ttl_secs: lifetime,
        // Left out of the request when the token does not renew.
        renew_secs: renew > lifetime ? renew : undefined,
        profile: name,
        machine,
      };
    },
    send: async (wanted) => {
      const current = visit;
      const address = { url: listing.url, fingerprint: listing.fingerprint };
      minting = true;
      el.cancel.disabled = true;
      try {
        const minted = await api.mintToken(wanted);
        if (current === visit) {
          showResult(minted, address);
        }
      } catch (error) {
        if (error.status === 0) {
          error.next =
            "The agent may be connected all the same. Press Cancel to look at your agents before you try again.";
        }
        throw error;
      } finally {
        if (current === visit) {
          minting = false;
        }
        el.cancel.disabled = false;
      }
    },
  });

  function showResult(minted, address) {
    const { profile, machine } = minted.credential;
    el.lines.value = shellLines(minted, address);
    el.resultText.textContent = `On ${machine}, paste these lines into the shell that starts ${profile}:`;
    show("result", `${profile} is ready to connect`);
    el.copy.focus();
  }

  async function copy() {
    const lines = el.lines.value;
    try {
      await navigator.clipboard.writeText(lines);
      if (lines && el.lines.value === lines) {
        el.copyStatus.textContent = "Copied.";
      }
    } catch {
      if (lines && el.lines.value === lines) {
        el.lines.focus();
        el.lines.select();
        el.copyStatus.textContent = "Copy the selected lines with your keyboard.";
      }
    }
  }

  async function backToList() {
    // The form may have failed after the board had acted, so read again.
    showList();
    el.title.focus();
    await refresh();
  }

  el.connect.addEventListener("click", () => openForm());
  el.close.addEventListener("click", close);
  el.cancel.addEventListener("click", backToList);
  el.done.addEventListener("click", backToList);
  el.copy.addEventListener("click", copy);
  el.lifetime.addEventListener("change", offerRenewals);
  el.renew.addEventListener("change", () => {
    renewal = Number(el.renew.value);
    explainRenewal();
  });
  el.dialog.addEventListener("cancel", (event) => {
    event.preventDefault();
    if (!minting) {
      close();
    }
  });
  // A browser may close a dialog without asking, on a second Escape.
  el.dialog.addEventListener("close", () => {
    if (listing) {
      close();
    }
  });

  return { open: () => getSession() && open(), close };
}
