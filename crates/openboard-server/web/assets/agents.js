import * as api from "./api.js";
import { h, keepFocus, timeElement } from "./dom.js";
import { bindSendForm, clearError, showError } from "./forms.js";

const HOUR = 3600;
const DAY = 24 * HOUR;
const LIFETIMES = [HOUR, 8 * HOUR, DAY, 7 * DAY, 30 * DAY, 90 * DAY];
const DEFAULT_LIFETIME = 8 * HOUR;
const RENEWALS = [7 * DAY, 30 * DAY, 90 * DAY];
const DEFAULT_RENEWAL = 30 * DAY;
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

function upTo(offered, max) {
  const allowed = offered.filter((seconds) => seconds < max);
  return [...allowed, max];
}

function shellQuote(value) {
  return /^[A-Za-z0-9_\-./:=@%+,]+$/.test(value) ? value : `'${value.replaceAll("'", "'\\''")}'`;
}

function shellLines(minted, { url, fingerprint }) {
  return [
    `export BOARD_URL=${shellQuote(url)}`,
    fingerprint ? `export BOARD_FINGERPRINT=${shellQuote(fingerprint)}` : "unset BOARD_FINGERPRINT",
    `export BOARD_TOKEN=${shellQuote(minted.token)}`,
    `export BOARD_NAME=${shellQuote(minted.board)}`,
    `export BOARD_AS=${shellQuote(minted.credential.profile)}`,
    "unset BOARD_LOGIN",
  ].join("\n");
}

function patternsIn(text) {
  return [...new Set(text.split(/[\s,]+/).filter(Boolean))];
}

// The board stores the scope a token asked for, which can be wider than what it gets.
function mintedByAgent(agent, token) {
  return agent.tokens.some((other) => other.credential.id === token.credential.parent);
}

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
  let listing = null;
  let board = null;
  let renewal = 0;
  let confirming = null;
  let minting = false;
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
  el.dialog.addEventListener("close", () => {
    if (listing) {
      close();
    }
  });

  return { open: () => getSession() && open(), close };
}
