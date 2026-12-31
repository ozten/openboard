import { UNSURE } from "./access-edit.js";
import { patternTitle, presetName, verbList, verbsText } from "./access-groups.js";
import * as api from "./api.js";
import { focusKey, h, keepFocus, timeElement } from "./dom.js";
import { showError } from "./forms.js";

const GONE = "That invite was used or ended meanwhile.";
const messageTime = new Intl.DateTimeFormat(undefined, {
  year: "numeric",
  month: "short",
  day: "numeric",
  hour: "numeric",
  minute: "2-digit",
  timeZoneName: "short",
});
const ADDRESS = /^[^@/\s]+@[^@/\s]+$/;

const offered = (listing) => (listing?.may_invite ? listing.provider : null);

function accessText(verbs) {
  return `${presetName(verbs)} (${verbsText(verbs)})`;
}

/**
 * The open invites of a board and the offer to make one. `reload` reads the
 * grants again, and `onOffer` hears that what can be offered changed.
 */
export function createInvites({ getBoard, reload, onOffer }) {
  const byId = (id) => document.getElementById(id);
  const el = {
    title: byId("threads-title"),
    give: byId("access-give"),
    saved: byId("access-saved"),
    made: byId("access-invited"),
    section: byId("access-invites"),
    list: byId("access-invites-list"),
  };
  let listing = null;
  let latest = 0;
  let visit = 0;
  let cancelling = null;

  const invites = () => listing?.invites || [];

  function leave() {
    visit += 1;
    cancelling = null;
    el.made.replaceChildren();
    render();
  }

  function clear() {
    latest += 1;
    cancelling = null;
    show(null);
  }

  function reset() {
    listing = null;
    latest += 1;
    leave();
  }

  async function read() {
    latest += 1;
    const turn = latest;
    let answer;
    try {
      answer = await api.listPersonInvites(getBoard());
    } catch {
      return;
    }
    if (turn === latest) {
      show(answer);
    }
  }

  function show(next) {
    const before = listing;
    listing = next;
    const recovered = cancelling?.unsure;
    if (recovered) {
      cancelling.unsure = false;
    }
    if (cancelling && !cancelling.busy && !invites().some((invite) => invite.id === cancelling.id)) {
      const held = el.list.contains(document.activeElement);
      cancelling = null;
      el.saved.textContent = GONE;
      if (held) {
        el.title.focus();
      }
    }
    if (recovered || JSON.stringify(before) !== JSON.stringify(next)) {
      render();
    }
    if (offered(before) !== offered(next)) {
      onOffer();
    }
  }

  /** What to say about `add`, a grant to a name nobody has, or null. */
  function offer({ grantee, verbs }, grants) {
    const provider = offered(listing);
    if (!provider || !ADDRESS.test(grantee)) {
      return null;
    }
    const line = (text) => h("p", { text });
    const unknown = "Nobody here has this address yet.";
    const held = verbList(verbs);
    const refusal =
      (held.length === 0 && "An invite has to give some access.") ||
      (held.includes("grant.manage") &&
        "An invite cannot give the right to manage access. Give it after they have signed in.");
    if (refusal) {
      return { ready: false, parts: [line(unknown), line(refusal)] };
    }
    const people = grants.filter((grant) => grant.grantee === "people" && !grant.expired && grant.verbs !== "none");
    return {
      ready: true,
      parts: [
        line(`${unknown} You can invite them: they sign in with ${provider}, and get this access at their first sign-in.`),
        held.includes("create") && line("They can make private channels and manage them."),
        people.length > 0 && line("They also get what All people has here:"),
        people.length > 0 &&
          h(
            "ul",
            null,
            people.map((grant) => h("li", { text: `${patternTitle(grant.pattern)}: ${accessText(grant.verbs)}` })),
          ),
      ].filter(Boolean),
    };
  }

  function create({ grantee, ...access }) {
    return api.createPersonInvite(getBoard(), { email: grantee, ...access });
  }

  function invited({ invite, provider }) {
    const until = messageTime.format(new Date(invite.expires_at));
    const message =
      `You're invited to ${getBoard()} on Open Board. Open ${location.origin} and choose ` +
      `“Sign in with ${provider}”, using ${invite.email}. The invite is open until ${until}.`;
    const field = h("textarea", { readonly: true, rows: "4", "aria-label": "Message to send" });
    field.value = message;
    const status = h("p", { class: "hint", role: "status" });
    const heading = h("h3", { id: "access-invited-title", tabindex: "-1", text: `Invite for ${invite.email}` });
    const copy = async () => {
      try {
        await navigator.clipboard.writeText(message);
        status.textContent = "Copied.";
      } catch {
        field.focus();
        field.select();
        status.textContent = "Copy the selected message with your keyboard.";
      }
    };
    const done = () => {
      el.made.replaceChildren();
      (el.give.offsetParent ? el.give : el.title).focus();
    };
    el.made.replaceChildren(
      h(
        "section",
        { class: "access-invited", "aria-labelledby": "access-invited-title", dataset: { invite: invite.id } },
        heading,
        h("p", { text: "The board sends no email. Send this to them yourself." }),
        field,
        status,
        h(
          "div",
          { class: "inline-row end" },
          h("button", { type: "button", text: "Done", on: { click: done } }),
          h("button", { type: "button", class: "primary", text: "Copy", on: { click: copy } }),
        ),
      ),
    );
    heading.focus();
  }

  function render() {
    el.section.hidden = invites().length === 0;
    keepFocus(el.list, () => el.list.replaceChildren(...invites().map(inviteItem)));
  }

  function inviteItem(invite) {
    return h(
      "li",
      { class: "access-grant" },
      h(
        "span",
        { class: "access-what" },
        h("span", { class: "handle access-who", text: invite.email }),
        h("span", { class: "hint", text: patternTitle(invite.pattern) }),
      ),
      h(
        "span",
        { class: "access-what" },
        h("span", { text: presetName(invite.verbs) }),
        h("span", { class: "hint", text: verbsText(invite.verbs) }),
        invite.grant_expires_at &&
          h("span", { class: "hint" }, "Access until ", timeElement(invite.grant_expires_at, "clock")),
      ),
      h("span", { class: "hint" }, "Open until ", timeElement(invite.expires_at, "clock")),
      h("span", { class: "hint", text: `Invited by ${invite.invited_by}` }),
      h(
        "span",
        { class: "access-actions" },
        h("button", {
          type: "button",
          text: "Cancel invite",
          "aria-label": `Cancel invite for ${invite.email}`,
          dataset: { fk: `invite-cancel ${invite.id}` },
          on: { click: () => ask(invite) },
        }),
      ),
      cancelling?.id === invite.id && confirmation(invite),
    );
  }

  function ask({ id }) {
    cancelling = { id, busy: false, unsure: false, error: null };
    el.saved.textContent = "";
    render();
    focusKey(el.list, `invite-keep ${id}`);
    el.list.querySelector(".access-confirm").scrollIntoView({ block: "nearest" });
  }

  function confirmation({ id, email }) {
    const box = h("div", { class: "error", role: "alert", hidden: true });
    if (cancelling.error) {
      showError(box, cancelling.error);
    }
    const keep = () => {
      cancelling = null;
      render();
      focusKey(el.list, `invite-cancel ${id}`);
    };
    return h(
      "div",
      { class: "confirm access-confirm", role: "group", "aria-label": "Confirm cancelling the invite" },
      h("p", { text: `Cancel the invite for ${email}? They will not be able to use it.` }),
      box,
      h(
        "div",
        { class: "inline-row end" },
        h("button", { type: "button", text: "Keep it", dataset: { fk: `invite-keep ${id}` }, on: { click: keep } }),
        h("button", {
          type: "button",
          class: "danger",
          text: "Yes, cancel invite",
          disabled: cancelling.busy || cancelling.unsure,
          dataset: { fk: `invite-yes ${id}` },
          on: { click: cancel },
        }),
      ),
    );
  }

  async function cancel() {
    const mine = cancelling;
    if (mine.busy || mine.unsure) {
      return;
    }
    const current = visit;
    mine.busy = true;
    mine.error = null;
    render();
    let failure = null;
    try {
      await api.cancelPersonInvite(getBoard(), mine.id);
    } catch (error) {
      failure = error;
    }
    if (current !== visit) {
      return;
    }
    mine.busy = false;
    if (failure && failure.code !== "not_found") {
      mine.unsure = failure.transient;
      mine.error = failure.transient ? { message: UNSURE, next: failure.message } : failure;
      render();
      if (mine === cancelling) {
        focusKey(el.list, `invite-keep ${mine.id}`);
      }
      await reload();
      return;
    }
    if (mine === cancelling) {
      cancelling = null;
    }
    if (el.made.firstElementChild?.dataset.invite === mine.id) {
      el.made.replaceChildren();
    }
    if (listing) {
      listing = { ...listing, invites: invites().filter((invite) => invite.id !== mine.id) };
    }
    el.saved.textContent = failure ? GONE : "Invite cancelled.";
    render();
    (failure || !el.give.offsetParent ? el.title : el.give).focus();
    await reload();
  }

  return { read, clear, reset, leave, offer, create, invited };
}
