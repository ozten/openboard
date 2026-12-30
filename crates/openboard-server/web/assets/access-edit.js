import { CUSTOM, GROUP_CHOICES, KEEP, UNTIL, activeGrantFor, draftOperation, effectText, endingText, presetVerbs, warningTexts } from "./access-form.js";
import { PRESETS, VERBS, patternTitle, presetName, verbList, whoText } from "./access-groups.js";
import * as api from "./api.js";
import { focusKey, h } from "./dom.js";
import { clearError, showError } from "./forms.js";

const PREVIEW_DELAY_MS = 300;
const CHANGED = "That grant changed meanwhile. The list shows how it stands now.";
const UNSURE = "The board did not confirm the change. Check the list before you try again.";

export const grantKey = (action, grant) => `${action} ${grant.pattern} ${grant.grantee}`;

function save(board, { add, change, remove }) {
  if (add) {
    return api.addGrant(board, add);
  }
  if (change) {
    const { id, ...body } = change;
    return api.changeGrant(board, id, body);
  }
  return api.removeGrant(board, remove.id);
}

function effectParts(operation, preview) {
  const ending = endingText(operation);
  return [...preview.effects.map((effect) => h("p", { text: effectText(effect) })), ending && h("p", { text: ending })].filter(
    Boolean,
  );
}

/**
 * The form that gives or changes access and the confirmation that removes
 * it. `reload` reads the grants again and says whether it could, `redraw`
 * rebuilds the list, and `onSaved` hears of each change made.
 */
export function createGrantEditor({ getBoard, getGrants, getNames, reload, redraw, onSaved }) {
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
    if (key !== form.key) {
      forget();
    }
    form.key = key;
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
    el.effect.replaceChildren();
    clearError(el.error);
    unconfirm();
    el.save.disabled = true;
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
      // A refusal would be the same again; only a passing failure is retried.
      form.key = error.transient ? null : JSON.stringify(operation);
      showError(el.error, error);
      return;
    }
    if (current !== visit || turn !== asked) {
      return;
    }
    if (form.preview && String(warningTexts(form.preview)) !== String(warningTexts(answer))) {
      unconfirm();
    }
    form.preview = answer;
    form.operation = operation;
    clearError(el.error);
    el.effect.replaceChildren(...effectParts(operation, answer));
    el.save.disabled = unsure;
  }

  function unconfirm() {
    el.confirm.hidden = true;
    el.confirm.replaceChildren();
    el.actions.hidden = false;
  }

  function askAgain(warnings) {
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
    el.confirm.replaceChildren(
      ...warnings.map((text) => h("p", { text })),
      h(
        "div",
        { class: "inline-row end" },
        back,
        h("button", { type: "button", class: "danger", text: "Yes, save", on: { click: () => submit(true) } }),
      ),
    );
    el.confirm.hidden = false;
    el.actions.hidden = true;
    back.focus();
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
    const warnings = warningTexts(form.preview);
    if (warnings.length > 0 && !confirmed) {
      return askAgain(warnings);
    }
    const current = visit;
    const target = operation.add || form.grant;
    const buttons = el.form.querySelectorAll("button");
    busy = true;
    buttons.forEach((button) => (button.disabled = true));
    try {
      await save(getBoard(), operation);
    } catch (error) {
      if (current !== visit) {
        return;
      }
      busy = false;
      buttons.forEach((button) => (button.disabled = false));
      if (operation.change && error.code === "not_found") {
        return changedMeanwhile();
      }
      forget();
      if (!error.transient) {
        showError(el.error, error);
        return;
      }
      unsure = true;
      showError(el.unsure, { message: UNSURE, next: error.message });
      el.heading.focus();
      await reload();
      return;
    }
    if (current !== visit) {
      return;
    }
    buttons.forEach((button) => (button.disabled = false));
    await finished(grantKey("change", target));
  }

  // ----- Removal, confirmed in the row -----------------------------------

  function openRemoval(grant) {
    reset();
    removal = { grant, preview: null, error: null, confirming: false };
    redraw();
    focusKey(el.list, `cancel ${grant.id}`);
    reveal();
    previewRemoval();
  }

  const reveal = () => el.list.querySelector(".access-confirm")?.scrollIntoView({ block: "nearest" });

  async function previewRemoval() {
    const current = visit;
    const mine = removal;
    let answer = null;
    let failure = null;
    try {
      answer = await api.previewGrant(getBoard(), { remove: { id: mine.grant.id } });
    } catch (error) {
      failure = error;
    }
    if (current !== visit || mine !== removal) {
      return;
    }
    if (failure && failure.code === "not_found") {
      return changedMeanwhile();
    }
    if (mine.preview && answer && String(warningTexts(mine.preview)) !== String(warningTexts(answer))) {
      mine.confirming = false;
    }
    const first = !mine.preview && !mine.error;
    mine.preview = answer;
    mine.error = failure;
    redraw();
    if (first) {
      reveal();
    }
  }

  async function remove() {
    const mine = removal;
    if (!mine.preview || busy || unsure) {
      return;
    }
    if (warningTexts(mine.preview).length > 0 && !mine.confirming) {
      mine.confirming = true;
      redraw();
      focusKey(el.list, `cancel ${mine.grant.id}`);
      reveal();
      return;
    }
    const current = visit;
    busy = true;
    redraw();
    try {
      await save(getBoard(), { remove: { id: mine.grant.id } });
    } catch (error) {
      if (current !== visit) {
        return;
      }
      busy = false;
      if (error.code === "not_found") {
        return changedMeanwhile();
      }
      mine.confirming = false;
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
    const warnings = confirming ? warningTexts(preview) : [];
    return h(
      "div",
      { class: "confirm access-confirm", role: "group", "aria-label": "Confirm removal" },
      h("p", { text: `Remove this grant for ${whoText(grant.grantee)}, ${patternTitle(grant.pattern)}?` }),
      preview && effectParts({ remove: true }, preview),
      !preview && !error && h("p", { class: "hint", text: "Working out the effect…" }),
      warnings.map((text) => h("p", { class: "access-warning", text })),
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
        h("button", {
          type: "button",
          class: "danger",
          text: confirming ? "Yes, remove" : "Remove",
          disabled: !preview || busy || unsure,
          dataset: { fk: `confirm ${grant.id}` },
          on: { click: remove },
        }),
      ),
    );
  }

  // ----- Following the list ----------------------------------------------

  /** The grants were read; `changed` says whether they differ from before. */
  function listRead(changed) {
    const again = changed || unsure;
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
    } else if (removal && again) {
      previewRemoval();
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

  return { openForm, openRemoval, removalParts, listRead, reset };
}
