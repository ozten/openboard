import { CUSTOM, GROUP_CHOICES, KEEP, UNTIL, activeGrantFor, datedEffectText, draftOperation, effectText, endingEffectText, endingText, moreText, namesBoard, presetVerbs, warningTexts } from "./access-form.js";
import { PRESETS, VERBS, patternTitle, presetName, verbList, whoText } from "./access-groups.js";
import * as api from "./api.js";
import { focusKey, h, timeElement } from "./dom.js";
import { clearError, showError } from "./forms.js";

const PREVIEW_DELAY_MS = 300;
const CHANGED = "That grant changed meanwhile. The list shows how it stands now.";
export const UNSURE = "The board did not confirm the change. Check the list before you try again.";
const LIST_REFUSALS = ["already_invited", "too_many_invites"];
const NAME_FIELD = "access-board-name";
const NAME_WARNINGS = "access-board-warnings";
const MEANWHILE = "Access changed while you were confirming.";

/** What the preview has checked about a name that nobody has: all but the end. */
const checkedAs = ({ grantee, pattern, verbs }) => JSON.stringify([grantee, pattern, verbs]);

export const grantKey = (action, grant) => `${action} ${grant.pattern} ${grant.grantee}`;

/** What the server must still find, given whether the board's name was typed. */
function conditionFor(preview, named) {
  if (!named) {
    return { keep_managed: true };
  }
  return { keep_managed_until: preview.unmanaged_from };
}

function save(board, { add, change, remove }, condition) {
  if (add) {
    return api.addGrant(board, add);
  }
  if (change) {
    const { id, ...body } = change;
    return api.changeGrant(board, id, body, condition);
  }
  return api.removeGrant(board, remove.id, condition);
}

const clock = (iso) => timeElement(iso, "clock").textContent;

/** Text with the commands in it, given between backticks, marked as such. */
const marked = (text) => text.split("`").map((part, index) => (index % 2 ? h("code", { text: part }) : part));

/**
 * What a preview showed, to tell whether it still does. An end counted from
 * now moves with every reading, so only the presence of its moments counts.
 */
function shownBy(operation, preview) {
  const moving = (operation.add || operation.change)?.expires_in_secs;
  const dates = ["at", "until", "unmanaged_from"];
  const still = (key, value) => (moving && dates.includes(key) ? Boolean(value) : value);
  const all = JSON.stringify(preview, still);
  return { warnings: String(warningTexts(JSON.parse(all))), all };
}

const warningLines = (preview, props) => warningTexts(preview, clock).map((text) => h("p", props, marked(text)));

function nameField(board, typed, { onInput, onEnter }) {
  const input = h("input", {
    id: NAME_FIELD,
    type: "text",
    "aria-describedby": NAME_WARNINGS,
    autocomplete: "off",
    autocapitalize: "none",
    spellcheck: "false",
    dataset: { fk: NAME_FIELD },
    on: {
      input: (event) => {
        event.stopPropagation();
        onInput(input.value);
      },
      change: (event) => event.stopPropagation(),
      keydown: (event) => {
        if (event.key === "Enter" && !event.isComposing) {
          event.preventDefault();
          event.stopPropagation();
          onEnter();
        }
      },
    },
  });
  input.value = typed;
  return h("div", { class: "access-name" }, h("label", { for: NAME_FIELD, text: `Type the board's name, ${board}, to confirm` }), input);
}

function effectParts(operation, preview) {
  const end = endingText(operation);
  const { effects, ending, more_later: more, others_affected: others } = preview;
  const line = (text) => h("p", { text });
  const last = new Map(effects.filter((e) => e.at).map((e) => [e.who, e]));
  return [
    ...effects.flatMap((effect) => {
      if (!effect.at) {
        return [line(effectText(effect, effect.until && clock(effect.until)))];
      }
      const dated = line(datedEffectText(effect, clock(effect.at)));
      return more.includes(effect.who) && last.get(effect.who) === effect ? [dated, line(moreText(effect.who))] : [dated];
    }),
    end && line(end),
    ending.length > 0 && h("p", { class: "access-when", text: "When it ends:" }),
    ...ending.map((effect) => line(endingEffectText(effect))),
    others && line("Others with grants of their own are affected too."),
  ].filter(Boolean);
}

/**
 * The form that gives or changes access and the confirmation that removes
 * it. `reload` reads the grants again and says whether it could, `redraw`
 * rebuilds the list, and `onSaved` hears of each change made.
 */
export function createGrantEditor({ getBoard, getGrants, getNames, invites, reload, redraw, onSaved }) {
  const byId = (id) => document.getElementById(id);
  const el = {
    title: byId("threads-title"),
    give: byId("access-give"),
    check: byId("access-check"),
    saved: byId("access-saved"),
    list: byId("access-groups"),
    form: byId("access-edit"),
    heading: byId("access-edit-title"),
    fixed: byId("access-edit-fixed"),
    whoField: byId("access-edit-who-field"),
    who: byId("access-edit-who"),
    names: byId("access-edit-names"),
    where: byId("access-edit-where"),
    channelField: byId("access-edit-channel-field"),
    channel: byId("access-edit-channel"),
    can: byId("access-edit-can"),
    verbs: byId("access-edit-verbs"),
    until: byId("access-edit-until"),
    notice: byId("access-edit-notice"),
    existing: byId("access-edit-existing"),
    effect: byId("access-edit-effect"),
    error: byId("access-edit-error"),
    unsure: byId("access-edit-unsure"),
    actions: byId("access-edit-actions"),
    cancel: byId("access-edit-cancel"),
    save: byId("access-edit-save"),
    confirm: byId("access-edit-confirm"),
  };
  el.can.append(...[...PRESETS.map(([name]) => name), CUSTOM].map((name) => h("option", { value: name, text: name })));
  el.verbs.append(...VERBS.map((verb) => h("label", null, h("input", { type: "checkbox", value: verb }), ` ${verb}`)));

  let visit = 0;
  let form = null;
  let removal = null;
  let timer = null;
  let asked = 0;
  let unsure = false;
  // The change whose outcome the board did not confirm.
  let failed = null;
  let busy = false;

  const boxes = () => [...el.verbs.querySelectorAll("input")];
  const checked = () => boxes().filter((box) => box.checked).map((box) => box.value);
  const check = (verbs) => boxes().forEach((box) => (box.checked = verbs.includes(box.value)));

  function reset() {
    visit += 1;
    busy = false;
    unsure = false;
    removal = null;
    el.saved.textContent = "";
    closeForm();
  }

  function closeForm() {
    clearTimeout(timer);
    asked += 1;
    form = null;
    el.form.reset();
    el.form.hidden = true;
    el.check.hidden = false;
    el.give.hidden = false;
    el.names.replaceChildren();
    el.effect.replaceChildren();
    el.confirm.replaceChildren();
    el.confirm.hidden = true;
    clearError(el.error);
    clearError(el.unsure);
  }

  function fillUntil(changing, value) {
    const options = changing ? [KEEP, ...UNTIL] : UNTIL;
    el.until.replaceChildren(...options.map(([key, text]) => h("option", { value: key, text })));
    el.until.value = value;
  }

  function openForm(grant = null, chosen = null) {
    reset();
    redraw();
    form = { grant, key: null, operation: null, preview: null, gone: false, can: null };
    el.form.hidden = false;
    el.check.hidden = true;
    el.give.hidden = true;
    el.heading.textContent = grant ? "Change access" : "Give access";
    el.fixed.hidden = !grant;
    el.whoField.hidden = Boolean(grant);
    el.where.hidden = Boolean(grant);
    if (grant) {
      el.fixed.replaceChildren(
        h("span", { text: `Who: ${whoText(grant.grantee)}` }),
        h("span", { text: `Where: ${patternTitle(grant.pattern)}` }),
      );
    }
    el.can.value = chosen ? chosen.can : grant ? presetName(grant.verbs) : "Read only";
    check(chosen ? chosen.checked : grant ? verbList(grant.verbs) : []);
    form.can = el.can.value;
    fillUntil(Boolean(grant), chosen ? chosen.until : grant ? KEEP[0] : UNTIL[0][0]);
    suggest();
    update();
    (grant ? el.heading : el.who).focus();
  }

  function suggest() {
    if (!form) {
      return;
    }
    const values = [...GROUP_CHOICES, ...getNames()];
    if (values.join("\n") !== [...el.names.options].map((option) => option.value).join("\n")) {
      el.names.replaceChildren(...values.map((value) => h("option", { value })));
    }
  }

  function draft() {
    const where = el.form.elements["access-edit-where"].value;
    return {
      id: form.grant && form.grant.id,
      who: form.grant ? form.grant.grantee : el.who.value,
      where,
      channel: el.channel.value,
      can: el.can.value,
      checked: checked(),
      until: el.until.value,
    };
  }

  function arrange() {
    const where = el.form.elements["access-edit-where"].value;
    el.channelField.hidden = Boolean(form.grant) || where === "board";
    const everyone = (form.grant ? form.grant.grantee : el.who.value.trim().toLowerCase()) === "everyone";
    for (const option of el.can.options) {
      option.disabled = everyone && option.value !== "No access";
    }
    if (everyone) {
      el.can.value = "No access";
      el.until.value = el.until.value === KEEP[0] ? KEEP[0] : "none";
    }
    for (const option of el.until.options) {
      option.disabled = everyone && option.value !== "none" && option.value !== KEEP[0];
    }
    el.verbs.hidden = el.can.value !== CUSTOM;
  }

  /**
   * Shows what the form now asks for, and previews it once it is complete.
   * With `again`, the same request is previewed anew and what is shown stays
   * until the answer arrives.
   */
  function update(again = false) {
    if (form && again) {
      form.unknown = null;
    }
    if (!form || busy) {
      return;
    }
    arrange();
    el.existing.hidden = true;
    el.notice.textContent = "";
    if (form.gone) {
      el.notice.textContent = "This grant changed or was removed meanwhile.";
      return forget();
    }
    const result = draftOperation(draft());
    const operation = result && result.operation;
    if (!operation) {
      forget();
      if (result) {
        showError(el.error, { message: result.problem });
      }
      return;
    }
    if (operation.add) {
      const existing = activeGrantFor(getGrants(), operation.add.grantee, operation.add.pattern);
      if (existing) {
        forget();
        form.existing = existing;
        el.notice.textContent = `${whoText(existing.grantee)} already has a grant there.`;
        el.existing.hidden = false;
        return;
      }
    }
    const key = JSON.stringify(operation);
    if (key === form.key && !again) {
      return;
    }
    if (operation.add) {
      const offer = form.unknown === checkedAs(operation.add) && invites.offer(operation.add, getGrants());
      if (offer) {
        forget();
        offerInvite(operation, offer);
        return;
      }
    }
    if (key !== form.key) {
      forget();
    }
    form.key = key;
    hold();
    clearTimeout(timer);
    const turn = ++asked;
    timer = setTimeout(() => preview(operation, turn), PREVIEW_DELAY_MS);
  }

  function forget() {
    clearTimeout(timer);
    asked += 1;
    form.key = null;
    form.preview = null;
    form.operation = null;
    form.refused = null;
    saveAs(false);
    el.effect.replaceChildren();
    clearError(el.error);
    unconfirm();
    el.save.disabled = true;
  }

  function saveAs(inviting) {
    form.inviting = inviting;
    el.save.textContent = inviting ? "Invite" : "Save";
  }

  /** The form stands ready to invite the name that nobody has. */
  function offerInvite(operation, { ready, parts }) {
    saveAs(true);
    form.unknown = checkedAs(operation.add);
    form.key = JSON.stringify(operation);
    form.operation = operation;
    el.effect.replaceChildren(...parts);
    if (form.key !== failed) {
      clearError(el.unsure);
    }
    if (ready) {
      release();
    } else {
      form.held = false;
    }
  }

  const confirmButtons = () => [el.save, ...el.confirm.querySelectorAll("button.danger")];
  const confirmName = () => el.confirm.querySelector("input");

  /** Saving under a confirmation that asks for the name waits for it. */
  function settle() {
    const field = confirmName();
    const unnamed = field && !namesBoard(field.value, getBoard());
    confirmButtons().forEach((button) => {
      button.disabled = busy || unsure || form.held || Boolean(button !== el.save && unnamed);
    });
  }

  /** Saving waits for the answer to the preview that is on its way. */
  function hold() {
    const held = confirmButtons().find((button) => button === document.activeElement);
    form.refocus = held ? held.textContent : form.refocus;
    form.held = true;
    settle();
  }

  function release() {
    form.held = false;
    settle();
    if (form.refocus && document.activeElement === document.body) {
      confirmButtons()
        .find((button) => button.textContent === form.refocus)
        ?.focus();
    }
    form.refocus = null;
  }

  async function preview(operation, turn) {
    const current = visit;
    let answer;
    try {
      answer = await api.previewGrant(getBoard(), operation);
    } catch (error) {
      if (current !== visit || turn !== asked) {
        return;
      }
      if (operation.change && error.code === "not_found") {
        form.gone = true;
        update();
        await reload();
        return;
      }
      forget();
      const offer = operation.add && error.code === "not_found" && invites.offer(operation.add, getGrants());
      if (offer) {
        offerInvite(operation, offer);
        return;
      }
      // A refusal would be the same again; only a passing failure is retried.
      form.key = error.transient ? null : JSON.stringify(operation);
      showError(el.error, error);
      return;
    }
    if (current !== visit || turn !== asked) {
      return;
    }
    const shown = shownBy(operation, answer);
    if (form.preview && form.shown.warnings !== shown.warnings) {
      unconfirm();
    } else if (!el.confirm.hidden) {
      el.confirm.querySelector(`#${NAME_WARNINGS}`).replaceChildren(...warningLines(answer));
      if (form.shown.all !== shown.all && confirmName()) {
        confirmName().value = "";
      }
    }
    saveAs(false);
    form.shown = shown;
    form.preview = answer;
    form.operation = operation;
    clearError(el.error);
    if (form.key !== failed) {
      clearError(el.unsure);
    }
    el.effect.replaceChildren(...effectParts(operation, answer));
    release();
    const ask = form.ask === form.key && warningTexts(answer).length > 0;
    form.ask = null;
    if (ask) {
      askAgain([MEANWHILE]);
    }
  }

  function unconfirm() {
    el.confirm.hidden = true;
    el.confirm.replaceChildren();
    el.actions.hidden = false;
  }

  function askAgain(notes = []) {
    const back = h("button", {
      type: "button",
      text: "Back",
      on: {
        click: () => {
          unconfirm();
          el.save.focus();
        },
      },
    });
    const yes = h("button", { type: "button", class: "danger", text: "Yes, save", on: { click: () => submit(true) } });
    const field =
      form.preview.leaves_unmanaged && nameField(getBoard(), "", { onInput: settle, onEnter: () => yes.click() });
    el.confirm.replaceChildren(
      ...notes.map((text) => h("p", { text })),
      h("div", { id: NAME_WARNINGS }, warningLines(form.preview)),
      ...(field ? [field] : []),
      h("div", { class: "inline-row end" }, back, yes),
    );
    el.confirm.hidden = false;
    el.actions.hidden = true;
    settle();
    (confirmName() || back).focus();
  }

  async function changedMeanwhile() {
    reset();
    el.saved.textContent = CHANGED;
    redraw();
    el.title.focus();
    await reload();
  }

  function finished(focus) {
    reset();
    el.saved.textContent = "Access saved.";
    redraw();
    onSaved();
    const current = visit;
    return reload().then(() => {
      if (current !== visit) {
        return;
      }
      if (!focus || !focusKey(el.list, focus)) {
        (el.give.offsetParent ? el.give : el.title).focus();
      }
    });
  }

  async function submit(confirmed = false) {
    const operation = form && form.operation;
    if (!operation || busy || unsure || el.save.disabled || JSON.stringify(operation) !== form.key) {
      return;
    }
    if (!confirmed && !el.confirm.hidden) {
      confirmName()?.focus();
      return;
    }
    const { inviting } = form;
    if (!inviting && warningTexts(form.preview).length > 0 && !confirmed) {
      return askAgain();
    }
    const field = confirmed && confirmName();
    const named = Boolean(field) && namesBoard(field.value, getBoard());
    const condition = !inviting && conditionFor(form.preview, named);
    const current = visit;
    const target = operation.add || form.grant;
    const buttons = el.form.querySelectorAll("button");
    busy = true;
    buttons.forEach((button) => (button.disabled = true));
    clearError(el.unsure);
    if (inviting) {
      clearError(el.error);
    }
    let made;
    try {
      made = await (inviting ? invites.create(operation.add) : save(getBoard(), operation, condition));
    } catch (error) {
      if (current !== visit) {
        return;
      }
      busy = false;
      buttons.forEach((button) => (button.disabled = false));
      if (operation.change && error.code === "not_found") {
        return changedMeanwhile();
      }
      if (inviting && error.status === 429) {
        showError(el.error, error);
        return;
      }
      forget();
      if (error.code === "leaves_unmanaged") {
        form.ask = JSON.stringify(operation);
        await reload();
        if (current === visit) {
          update();
        }
        return;
      }
      if (!error.transient) {
        showError(el.error, error);
        if (inviting) {
          form.key = JSON.stringify(operation);
          form.refused = error.code;
        }
        return;
      }
      unsure = true;
      failed = JSON.stringify(operation);
      showError(el.unsure, { message: UNSURE, next: error.message });
      el.heading.focus();
      if (inviting) {
        // A failure here is met again, and retried, by the reload.
        await invites.read().catch(() => {});
      }
      await reload();
      return;
    }
    if (current !== visit) {
      return;
    }
    buttons.forEach((button) => (button.disabled = false));
    if (inviting) {
      reset();
      redraw();
      invites.showMessage(made);
      await reload();
      return;
    }
    await finished(grantKey("change", target));
  }

  // ----- Removal, confirmed in the row -----------------------------------

  function openRemoval(grant) {
    reset();
    removal = { grant, preview: null, error: null, confirming: false, pending: false, refocus: false, turn: 0, typed: "" };
    redraw();
    focusKey(el.list, `cancel ${grant.id}`);
    reveal();
    previewRemoval();
  }

  const reveal = () => el.list.querySelector(".access-confirm")?.scrollIntoView({ block: "nearest" });

  /** With `keep`, what was said about a failed removal stays. */
  async function previewRemoval({ keep = false } = {}) {
    const current = visit;
    const mine = removal;
    if (mine.preview) {
      const held = document.activeElement?.dataset.fk === `confirm ${mine.grant.id}`;
      mine.refocus ||= held;
      mine.pending = true;
      redraw();
    }
    const turn = ++mine.turn;
    let answer = null;
    let failure = null;
    try {
      answer = await api.previewGrant(getBoard(), { remove: { id: mine.grant.id } });
    } catch (error) {
      failure = error;
    }
    if (current !== visit || mine !== removal || turn !== mine.turn) {
      return;
    }
    if (failure && failure.code === "not_found") {
      return changedMeanwhile();
    }
    const operation = { remove: { id: mine.grant.id } };
    const shown = answer && shownBy(operation, answer);
    if (!shown || (mine.preview && mine.shown.warnings !== shown.warnings)) {
      mine.confirming = false;
    }
    if (!shown || (mine.preview && mine.shown.all !== shown.all)) {
      mine.typed = "";
    }
    mine.shown = shown;
    if (answer && !keep) {
      mine.unsure = null;
    }
    mine.pending = false;
    const first = !mine.preview && !mine.error;
    mine.preview = answer;
    mine.error = failure || (keep ? mine.error : null);
    const ask = mine.ask && answer && warningTexts(answer).length > 0;
    mine.ask &&= !answer;
    if (ask) {
      mine.confirming = true;
      mine.note = MEANWHILE;
    }
    redraw();
    if (ask) {
      focusKey(el.list, answer.leaves_unmanaged ? NAME_FIELD : `cancel ${mine.grant.id}`);
    }
    if (first || ask) {
      reveal();
    }
    if (mine.refocus && document.activeElement === document.body) {
      focusKey(el.list, `confirm ${mine.grant.id}`);
    }
    mine.refocus = false;
  }

  const unnamed = ({ confirming, preview, typed }) =>
    confirming && preview.leaves_unmanaged && !namesBoard(typed, getBoard());

  async function remove() {
    const mine = removal;
    if (!mine.preview || mine.pending || busy || unsure || unnamed(mine)) {
      return;
    }
    if (warningTexts(mine.preview).length > 0 && !mine.confirming) {
      mine.confirming = true;
      mine.note = null;
      mine.typed = "";
      redraw();
      focusKey(el.list, mine.preview.leaves_unmanaged ? NAME_FIELD : `cancel ${mine.grant.id}`);
      reveal();
      return;
    }
    const current = visit;
    const condition = conditionFor(mine.preview, mine.confirming && mine.preview.leaves_unmanaged);
    busy = true;
    mine.unsure = null;
    mine.error = null;
    redraw();
    try {
      await save(getBoard(), { remove: { id: mine.grant.id } }, condition);
    } catch (error) {
      if (current !== visit) {
        return;
      }
      busy = false;
      if (error.code === "not_found") {
        return changedMeanwhile();
      }
      mine.confirming = false;
      mine.typed = "";
      if (error.code === "leaves_unmanaged") {
        mine.stale = false;
        mine.ask = true;
        mine.preview = null;
        redraw();
        focusKey(el.list, `cancel ${mine.grant.id}`);
        await reload();
        if (current === visit && mine === removal) {
          previewRemoval();
        }
        return;
      }
      if (error.transient) {
        unsure = true;
        mine.unsure = { message: UNSURE, next: error.message };
      } else {
        mine.error = error;
      }
      redraw();
      focusKey(el.list, `cancel ${mine.grant.id}`);
      if (unsure) {
        await reload();
      }
      // The list changed while the removal was on its way.
      if (current === visit && mine === removal && mine.stale) {
        mine.stale = false;
        previewRemoval({ keep: true });
      }
      return;
    }
    if (current === visit) {
      await finished(null);
    }
  }

  function removalParts(grant) {
    if (!removal || removal.grant.id !== grant.id) {
      return null;
    }
    const { preview, confirming } = removal;
    const error = removal.unsure || removal.error;
    const box = h("div", { class: "error", role: "alert", hidden: true });
    if (error) {
      showError(box, error);
    }
    const warnings = confirming && preview ? warningLines(preview, { class: "access-warning" }) : [];
    const blocked = () => !preview || removal.pending || busy || unsure || unnamed(removal);
    const yes = h("button", {
      type: "button",
      class: "danger",
      text: confirming ? "Yes, remove" : "Remove",
      disabled: blocked(),
      dataset: { fk: `confirm ${grant.id}` },
      on: { click: remove },
    });
    const field =
      confirming &&
      preview?.leaves_unmanaged &&
      nameField(getBoard(), removal.typed, {
        onInput: (value) => {
          removal.typed = value;
          yes.disabled = blocked();
        },
        onEnter: () => yes.click(),
      });
    return h(
      "div",
      { class: "confirm access-confirm", role: "group", "aria-label": "Confirm removal" },
      h("p", { text: `Remove this grant for ${whoText(grant.grantee)}, ${patternTitle(grant.pattern)}?` }),
      preview && effectParts({ remove: true }, preview),
      !preview && !error && h("p", { class: "hint", text: "Working out the effect…" }),
      confirming && removal.note && h("p", { text: removal.note }),
      warnings.length > 0 && h("div", { id: NAME_WARNINGS }, warnings),
      field,
      box,
      h(
        "div",
        { class: "inline-row end" },
        h("button", {
          type: "button",
          text: "Cancel",
          dataset: { fk: `cancel ${grant.id}` },
          on: {
            click: () => {
              reset();
              redraw();
              focusKey(el.list, grantKey("remove", grant));
            },
          },
        }),
        yes,
      ),
    );
  }

  // ----- Following the list ----------------------------------------------

  /** The grants were read; `changed` says whether they differ from before. */
  function listRead(changed) {
    const recovered = unsure;
    const again = changed || recovered;
    unsure = false;
    const grants = getGrants();
    const listed = (grant) => grants.some((other) => other.id === grant.id);
    if (grants.length === 0 && (form || removal) && !busy) {
      reset();
      el.saved.textContent = CHANGED;
      return;
    }
    if (removal && !listed(removal.grant) && !busy) {
      reset();
      el.saved.textContent = CHANGED;
    } else if (removal && changed && !busy) {
      previewRemoval();
    } else if (removal && changed) {
      removal.stale = true;
    } else if (removal && recovered) {
      redraw();
    }
    if (form && !busy) {
      form.gone ||= Boolean(form.grant) && !listed(form.grant);
      suggest();
      if (again || form.gone) {
        update(true);
      }
    }
  }

  el.give.addEventListener("click", () => openForm());
  el.cancel.addEventListener("click", () => {
    const grant = form.grant;
    reset();
    if (!grant || !focusKey(el.list, grantKey("change", grant))) {
      el.give.focus();
    }
  });
  el.existing.addEventListener("click", () => {
    const { can, until } = draft();
    openForm(form.existing, { can, until, checked: checked() });
  });
  el.can.addEventListener("change", () => {
    if (el.can.value === CUSTOM) {
      check(presetVerbs(form.can));
    }
    form.can = el.can.value;
  });
  el.form.addEventListener("input", () => update());
  el.form.addEventListener("change", () => update());
  el.form.addEventListener("focusin", suggest);
  el.form.addEventListener("submit", (event) => {
    event.preventDefault();
    submit();
  });
  el.form.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
      event.preventDefault();
      el.form.requestSubmit();
    }
  });

  /** The invites were read anew. A refusal stays, unless the list explains it. */
  function invitesRead() {
    if (!form || form.grant) {
      return;
    }
    if (!form.refused || LIST_REFUSALS.includes(form.refused)) {
      update(true);
    } else {
      form.unknown = null;
    }
  }

  return { openForm, openRemoval, removalParts, listRead, reset, invitesRead };
}
