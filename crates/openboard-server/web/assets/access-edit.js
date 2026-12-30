import { CUSTOM, GROUP_CHOICES, KEEP, UNTIL, activeGrantFor, datedEffectText, draftOperation, effectText, endingEffectText, endingText, moreText, presetVerbs, warningTexts } from "./access-form.js";
import { PRESETS, VERBS, patternTitle, presetName, verbList, whoText } from "./access-groups.js";
import * as api from "./api.js";
import { focusKey, h, timeElement } from "./dom.js";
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
  const end = endingText(operation);
  const { effects, ending, more_later: more, others_affected: others } = preview;
  const line = (text) => h("p", { text });
  const date = (iso) => timeElement(iso, "clock").textContent;
  const last = new Map(effects.filter((e) => e.at).map((e) => [e.who, e]));
  return [
    ...effects.flatMap((effect) => {
      if (!effect.at) {
        return [line(effectText(effect, effect.until && date(effect.until)))];
      }
      const dated = line(datedEffectText(effect, date(effect.at)));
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
    el.effect.replaceChildren();
    clearError(el.error);
    unconfirm();
    el.save.disabled = true;
  }

  const confirmButtons = () => [el.save, ...el.confirm.querySelectorAll("button.danger")];

  /** Saving waits for the answer to the preview that is on its way. */
  function hold() {
    const held = confirmButtons().find((button) => button === document.activeElement);
    form.refocus = held ? held.textContent : form.refocus;
    confirmButtons().forEach((button) => (button.disabled = true));
  }

  function release() {
    confirmButtons().forEach((button) => (button.disabled = unsure));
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
    if (form.key !== failed) {
      clearError(el.unsure);
    }
    el.effect.replaceChildren(...effectParts(operation, answer));
    release();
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
    clearError(el.unsure);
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
      failed = JSON.stringify(operation);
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
    removal = { grant, preview: null, error: null, confirming: false, pending: false, refocus: false, turn: 0 };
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
    if (!answer || (mine.preview && String(warningTexts(mine.preview)) !== String(warningTexts(answer)))) {
      mine.confirming = false;
    }
    if (answer && !keep) {
      mine.unsure = null;
    }
    mine.pending = false;
    const first = !mine.preview && !mine.error;
    mine.preview = answer;
    mine.error = failure || (keep ? mine.error : null);
    redraw();
    if (first) {
      reveal();
    }
    if (mine.refocus && document.activeElement === document.body) {
      focusKey(el.list, `confirm ${mine.grant.id}`);
    }
    mine.refocus = false;
  }

  async function remove() {
    const mine = removal;
    if (!mine.preview || mine.pending || busy || unsure) {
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
    mine.unsure = null;
    mine.error = null;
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
    const warnings = confirming && preview ? warningTexts(preview) : [];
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
          disabled: !preview || removal.pending || busy || unsure,
          dataset: { fk: `confirm ${grant.id}` },
          on: { click: remove },
        }),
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

  return { openForm, openRemoval, removalParts, listRead, reset };
}
