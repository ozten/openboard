import * as api from "./api.js";
import { focusKey, h, keepFocus, timeElement } from "./dom.js";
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

function parseObject(text) {
  try {
    const value = JSON.parse(text);
    return value !== null && typeof value === "object" && !Array.isArray(value) ? value : null;
  } catch {
    return null;
  }
}

function skillRecord(agent, skillId) {
  return (agent.vouched || []).find((record) => record.id === skillId);
}

function isApproved(agent, skillId) {
  const record = skillRecord(agent, skillId);
  return record !== undefined && record.level !== "self";
}

function levelText(record, own) {
  if (record && record.level === "check") {
    return "Checked by the board";
  }
  if (record && record.level === "owner") {
    return own ? "Approved by you" : `Approved by ${record.vouched_by}`;
  }
  return "Not approved";
}

function wantedItem({ id, level, required, tasks }) {
  const at = required && level !== "owner" ? ` at level ${level}` : "";
  return h(
    "li",
    null,
    h("code", { text: id }),
    ` ${required ? "required" : "preferred"} by ${plural(tasks, "task")}${at}`,
  );
}

function skillList(label, entries) {
  if (!entries || entries.length === 0) {
    return null;
  }
  return h(
    "div",
    { class: "skill-extra" },
    h("span", { class: "hint", text: label }),
    h("ul", { "aria-label": label }, entries.map((entry) => h("li", { class: "agent-said", text: entry }))),
  );
}

function manifestParts(agent, { own = false, actions } = {}) {
  const { manifest } = agent;
  if (!manifest) {
    return [h("p", { class: "hint", text: "It has not said what it can do yet." })];
  }
  return [
    h("p", { class: "agent-said", text: manifest.description }),
    manifest.skills.length > 0 &&
      h(
        "ul",
        { class: "agent-skills", "aria-label": "Skills" },
        manifest.skills.map((skill) =>
          h(
            "li",
            null,
            h(
              "details",
              null,
              h(
                "summary",
                { dataset: { fk: `skill ${agent.id} ${skill.id}` } },
                h("span", { text: skill.name }),
                " ",
                h("code", { text: skill.id }),
                " ",
                h("span", {
                  class: isApproved(agent, skill.id) ? "skill-level approved" : "skill-level",
                  text: levelText(skillRecord(agent, skill.id), own),
                }),
              ),
              h("p", { class: "agent-said", text: skill.description }),
              skillList("Tags", skill.tags),
              skillList("Examples", skill.examples),
              actions && actions(skill),
            ),
          ),
        ),
      ),
  ];
}

function keepOpen(container, rebuild) {
  const opened = () => container.querySelectorAll("details[open] > summary[data-fk]");
  const keys = new Set([...opened()].map((summary) => summary.dataset.fk));
  rebuild();
  for (const summary of container.querySelectorAll("summary[data-fk]")) {
    if (keys.has(summary.dataset.fk)) {
      summary.parentElement.open = true;
    }
  }
}

function answersFor(agent) {
  if (agent.kind === "personal") {
    return agent.owner ? `Acts for ${agent.owner}` : null;
  }
  return agent.contact ? `Ask ${agent.contact} about it` : "Run by the operator";
}

function otherItem(agent) {
  const who = answersFor(agent);
  return h(
    "li",
    { class: "agent-item" },
    h("div", { class: "agent-head" }, h("span", { class: "handle", text: agent.handle })),
    who && h("p", { class: "hint", text: who }),
    !agent.connected && h("p", { class: "hint", text: "Not connected" }),
    manifestParts(agent),
  );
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
    claims: byId("agents-claims"),
    others: byId("agents-others"),
    othersTitle: byId("agents-others-title"),
    othersStatus: byId("agents-others-status"),
    othersError: byId("agents-others-error"),
    othersList: byId("agents-others-list"),
    wanted: byId("agents-wanted"),
    wantedTitle: byId("agents-wanted-title"),
    wantedList: byId("agents-wanted-list"),
    wantedMore: byId("agents-wanted-more"),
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
    manifestField: byId("agent-manifest-field"),
    manifest: byId("agent-manifest"),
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
  let listingAsked = 0;
  let board = null;
  let renewal = 0;
  let confirming = null;
  let minting = false;
  let visit = 0;
  let others = null;
  let othersAsked = 0;
  let wanted = null;
  let wantedAsked = 0;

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

  async function refreshOthers() {
    const current = visit;
    const asked = ++othersAsked;
    const on = getBoard();
    if (others && others.board !== on) {
      others = null;
    }
    others = others || { board: on, agents: null, error: null };
    render();
    if (!on) {
      return;
    }
    let answer;
    try {
      const { agents } = await api.listBoardAgents(on);
      answer = { board: on, agents, error: null };
    } catch (error) {
      answer = { board: on, agents: null, error };
    }
    if (current === visit && asked === othersAsked && on === getBoard()) {
      others = answer;
      render();
    }
  }

  async function refreshWanted() {
    const current = visit;
    const asked = ++wantedAsked;
    const on = getBoard();
    if (wanted && wanted.board !== on) {
      wanted = null;
      render();
    }
    if (!on) {
      return;
    }
    let answer = null;
    try {
      const { wanted: skills, wanted_more: more } = await api.listBoardSkills(on);
      answer = { board: on, skills, more };
    } catch {
      answer = null;
    }
    if (current === visit && asked === wantedAsked && on === getBoard()) {
      wanted = answer;
      render();
    }
  }

  function refreshBoard() {
    refreshOthers();
    refreshWanted();
  }

  async function refresh() {
    const current = visit;
    const asked = ++listingAsked;
    refreshBoard();
    try {
      const answer = await api.listAgents();
      if (current !== visit || asked !== listingAsked) {
        return false;
      }
      listing = answer;
      render();
      return true;
    } catch (error) {
      if (current === visit && asked === listingAsked) {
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
    others = null;
    wanted = null;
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
    others = null;
    wanted = null;
    el.manifestField.open = false;
    el.lines.value = "";
    el.copyStatus.textContent = "";
    el.form.reset();
    clearError(el.formError);
    clearError(el.error);
    el.list.replaceChildren();
    el.unnamedList.replaceChildren();
    el.unnamed.hidden = true;
    el.others.hidden = true;
    el.othersList.replaceChildren();
    clearError(el.othersError);
    el.wanted.hidden = true;
    el.wantedList.replaceChildren();
    el.claims.hidden = true;
    el.suggestions.replaceChildren();
    el.dialog.close();
  }

  function render() {
    el.connect.disabled = !listing;
    const agents = listing ? listing.agents : [];
    const unnamed = (listing && listing.unnamed_tokens) || [];
    const own = new Set(agents.map((agent) => agent.id));
    const rest = listing && others && others.agents ? others.agents.filter((agent) => !own.has(agent.id)) : [];
    keepFocus(el.listView, () => {
      keepOpen(el.listView, () => {
        el.list.replaceChildren(...agents.map(agentItem));
        el.unnamedList.replaceChildren(...unnamed.map((token) => tokenItem(token, { of: "the token", name: token.credential.id })));
        el.othersList.replaceChildren(...rest.map(otherItem));
      });
    });
    renderOthersState(rest);
    renderWanted();
    el.claims.hidden = ![...agents, ...rest].some((agent) => agent.manifest && agent.manifest.skills.length > 0);
    el.unnamed.hidden = unnamed.length === 0;
    el.empty.hidden = agents.length > 0;
    el.empty.textContent = listing
      ? "You have no agents yet. An agent you connect acts for you and can never do more than you can."
      : "Loading your agents…";
  }

  function renderOthersState(rest) {
    el.others.hidden = !(listing && others && others.board);
    if (el.others.hidden) {
      return;
    }
    el.othersTitle.textContent = `Other agents on ${others.board}`;
    clearError(el.othersError);
    if (others.error) {
      showError(el.othersError, others.error);
    }
    el.othersStatus.hidden = Boolean(others.error) || rest.length > 0;
    el.othersStatus.textContent = others.agents ? "No other agents on this board." : "Loading other agents…";
  }

  function renderWanted() {
    const skills = listing && wanted ? wanted.skills : [];
    const more = Boolean(listing && wanted && wanted.more);
    el.wanted.hidden = skills.length === 0 && !more;
    el.wantedTitle.textContent = wanted ? `Skills wanted on ${wanted.board}` : "";
    el.wantedList.replaceChildren(...skills.map(wantedItem));
    el.wantedMore.hidden = !more;
  }

  function approve(agent, skills) {
    return api.vouch(agent.id, { declared_at: agent.declared_at, approve: skills });
  }

  async function approvalFailed(error) {
    showError(el.error, error);
    if (error.code === "revision_conflict" || error.status === 404) {
      await refresh();
    }
  }

  function skillActions(agent, skill) {
    const record = skillRecord(agent, skill.id);
    if (record && record.level === "check") {
      return null;
    }
    const approved = isApproved(agent, skill.id);
    const key = `vouch ${agent.id} ${skill.id}`;
    const button = h("button", {
      type: "button",
      text: approved ? "Withdraw approval" : "Approve",
      "aria-label": approved
        ? `Withdraw approval of the skill ${skill.name} of ${agent.name}`
        : `Approve the skill ${skill.name} of ${agent.name}`,
      dataset: { fk: key },
      on: {
        click: async () => {
          const current = visit;
          button.disabled = true;
          confirming = null;
          clearError(el.error);
          try {
            await (approved ? api.vouch(agent.id, { withdraw: [skill.id] }) : approve(agent, [skill.id]));
            if (current === visit) {
              await refresh();
            }
          } catch (error) {
            if (current === visit) {
              await approvalFailed(error);
            }
          }
          if (current === visit) {
            button.disabled = false;
            if (!focusKey(el.listView, key)) {
              el.title.focus();
            }
          }
        },
      },
    });
    return h("div", { class: "skill-actions" }, button);
  }

  function approveAll(agent) {
    const skills = agent.manifest ? agent.manifest.skills : [];
    const unapproved = skills.filter((skill) => !isApproved(agent, skill.id)).map((skill) => skill.id);
    if (unapproved.length < 2) {
      return null;
    }
    const key = `approve ${agent.id}`;
    const label = `Approve all ${unapproved.length} skills`;
    return [
      h("button", {
        type: "button",
        text: label,
        "aria-label": `${label} of ${agent.name}`,
        dataset: { fk: `ask ${key}` },
        on: {
          click: () => {
            for (const summary of el.list.querySelectorAll("summary[data-fk]")) {
              if (summary.dataset.fk.startsWith(`skill ${agent.id} `)) {
                summary.parentElement.open = true;
              }
            }
            ask(key);
          },
        },
      }),
      confirming === key &&
        confirmation({
          key,
          question: `${label} of ${agent.name}? This says you trust it to do them.`,
          label,
          tone: "primary",
          action: () => approve(agent, unapproved),
          failed: approvalFailed,
        }),
    ];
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
      manifestParts(agent, { own: true, actions: (skill) => skillActions(agent, skill) }),
      approveAll(agent),
      confirming === agent.id &&
        confirmation({
          key: agent.id,
          question: `Revoke ${agent.name}? It is signed out on every machine at once. Its messages stay.`,
          label: "Revoke agent",
          action: () => api.revokeAgent(agent.id),
          goneIsDone: true,
        }),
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
        confirmation({
          key: credential.id,
          question: `Revoke ${which}? It stops working at once.`,
          label: "Revoke",
          action: () => api.revokeToken(credential.id),
          goneIsDone: true,
        }),
    );
  }

  function ask(id) {
    confirming = id;
    clearError(el.error);
    render();
    el.listView.querySelector(".confirm button").focus();
  }

  function confirmation({ key, question, label, action, tone = "danger", goneIsDone = false, failed }) {
    const answered = () => {
      confirming = null;
      render();
    };
    const yes = h("button", {
      type: "button",
      class: tone,
      text: label,
      on: {
        click: async () => {
          const current = visit;
          yes.disabled = true;
          try {
            await action();
          } catch (error) {
            if (current !== visit) {
              return;
            }
            if (!goneIsDone || error.status !== 404) {
              answered();
              if (failed) {
                await failed(error);
                if (current === visit) {
                  el.title.focus();
                }
              } else {
                showError(el.error, error);
              }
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
      { class: tone === "danger" ? "confirm" : "confirm confirm-plain", role: "group", "aria-label": "Confirm" },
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
                if (button.dataset.fk === `ask ${key}`) {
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
    el.manifestField.open = false;
    el.manifestField.hidden = Boolean(agent);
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
      const pasted = el.manifestField.hidden ? "" : el.manifest.value.trim();
      const manifest = pasted ? parseObject(pasted) : undefined;
      if (manifest === null) {
        showError(el.formError, new Error("The manifest is not a JSON object. Paste all of it, from { to }."));
        el.manifestField.open = true;
        el.manifest.focus();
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
        manifest,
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

  function boardChanged() {
    if (el.dialog.open) {
      refreshBoard();
    }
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

  return { open: () => getSession() && open(), close, boardChanged };
}
