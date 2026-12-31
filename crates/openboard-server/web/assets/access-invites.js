import { UNSURE } from "./access-edit.js";
import { groupGrants, patternTitle, presetName, verbList, verbsText } from "./access-groups.js";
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

function accessText(verbs) {
  const preset = presetName(verbs);
  return preset === "No access" ? preset : `${preset} (${verbsText(verbs)})`;
}

/** Whether every channel of the pattern `inner` is one of `outer`'s. */
function covers(outer, inner) {
  if (outer === "*" || outer === inner) {
    return true;
  }
  return outer.endsWith("/") && (inner.startsWith(outer) || inner === outer.slice(0, -1));
}

const listOf = (some, text) =>
  h(
    "ul",
    null,
    groupGrants(some).flatMap(({ title, grants }) => grants.map((grant) => h("li", { text: text(title, grant) }))),
  );

/**
 * The places inside `pattern` that stay closed to someone invited there: a
 * narrower grant of no access to everyone, unless All people has one there.
 */
function closedLines(pattern, grants) {
  const closed = grants.filter(
    (grant) =>
      grant.grantee === "everyone" &&
      grant.pattern !== pattern &&
      covers(pattern, grant.pattern) &&
      !grants.some((other) => other.grantee === "people" && !other.expired && other.pattern === grant.pattern),
  );
  return closed.length === 0 ? [] : [h("p", { text: "Nobody has access in:" }), listOf(closed, (place) => place)];
}

/**
 * What the grants to All people still give someone invited at `pattern`:
 * a grant of their own beats one at that pattern, and a narrower one beats
 * theirs.
 */
function peopleLines(pattern, grants) {
  const people = grants.filter((grant) => grant.grantee === "people" && !grant.expired && grant.pattern !== pattern);
  const inside = people.filter((grant) => covers(pattern, grant.pattern));
  const outside = people.filter((grant) => !inside.includes(grant));
  const gives = (grant) => grant.verbs !== "none";
  const elsewhere = outside.filter(
    (grant) => gives(grant) || outside.some((wider) => gives(wider) && covers(wider.pattern, grant.pattern)),
  );
  const listed = (title, some) =>
    some.length === 0
      ? []
      : [
          h("p", { text: title }),
          listOf(some, (place, grant) => `${place}: ${accessText(grant.verbs)}`),
        ];
  return [
    ...listed("They also get what All people has elsewhere:", elsewhere),
    ...listed("All people's access replaces this one in:", inside),
  ];
}

/**
 * The open invites of a board and the offer to make one. `reload` reads the
 * grants again, `onStale` asks for that later, and `onOffer` hears that what
 * can be offered may have changed.
 */
export function createInvites({ getBoard, reload, onStale, onOffer }) {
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
  const offers = () => Boolean(listing?.may_invite && listing.provider && listing.url);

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
    } catch (error) {
      if (turn === latest && error.transient) {
        throw error;
      }
      return;
    }
    if (turn === latest) {
      show(answer);
    }
  }

  function show(next) {
    const changed = JSON.stringify(listing) !== JSON.stringify(next);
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
    const panel = el.made.firstElementChild;
    if (panel && !invites().some((invite) => invite.id === panel.dataset.invite)) {
      const held = panel.contains(document.activeElement);
      el.made.replaceChildren();
      if (held) {
        el.title.focus();
      }
    }
    if (recovered || changed) {
      render();
    }
    if (changed) {
      onOffer();
    }
  }

  /** What to say about `add`, a grant to a name nobody has, or null. */
  function offer({ grantee, pattern, verbs, expires_in_secs: lasts }, grants) {
    if (!offers() || !ADDRESS.test(grantee)) {
      return null;
    }
    const line = (text) => h("p", { text });
    const refused = (...texts) => ({ ready: false, parts: texts.map(line) });
    if (invites().some((invite) => invite.email === grantee.toLowerCase())) {
      return refused("This address already has an open invite. Cancel it to make another.");
    }
    const unknown = "Nobody here has this address yet.";
    const held = verbList(verbs);
    if (held.length === 0) {
      return refused(unknown, "An invite has to give some access.");
    }
    if (held.includes("grant.manage")) {
      return refused(unknown, "An invite cannot give the right to manage access. Give it after they have signed in.");
    }
    const end = lasts && timeElement(new Date(Date.now() + lasts * 1000).toISOString(), "clock").title;
    return {
      ready: true,
      parts: [
        line(
          `${unknown} You can invite them: they sign in with ${listing.provider}, and get this access at their first sign-in.`,
        ),
        end && line(`The access ends ${end}, counted from now, also if they sign in later.`),
        held.includes("create") && line("They can make private channels and manage them."),
        ...peopleLines(pattern, grants),
        ...closedLines(pattern, grants),
      ].filter(Boolean),
    };
  }

  /** The list is read again however this ends, for as long as the board is the same. */
  async function create({ grantee, ...access }) {
    const board = getBoard();
    try {
      return await api.createPersonInvite(board, { email: grantee, ...access });
    } finally {
      if (getBoard() === board) {
        read().catch(onStale);
      }
    }
  }

  /** Shows the message to send. `back` is the `data-fk` that Done returns to. */
  function showMessage({ invite, provider, url }, back = null) {
    const until = messageTime.format(new Date(invite.expires_at));
    const message =
      `You're invited to ${getBoard()} on Openboard. Open ${url} and choose ` +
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
      if (!back || !focusKey(el.list, back)) {
        (el.give.offsetParent ? el.give : el.title).focus();
      }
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
    const show = `invite-show ${invite.id}`;
    return h(
      "li",
      { class: "access-grant", dataset: { invite: invite.id } },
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
        offers() &&
          h("button", {
            type: "button",
            text: "Show message",
            "aria-label": `Show message for ${invite.email}`,
            dataset: { fk: show },
            on: { click: () => showMessage({ invite, provider: listing.provider, url: listing.url }, show) },
          }),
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
    const row = document.activeElement.closest("li");
    const held = document.activeElement === document.body || row?.dataset.invite === mine.id;
    if (failure && failure.code !== "not_found") {
      mine.unsure = failure.transient && failure.status !== 429;
      mine.error = mine.unsure ? { message: UNSURE, next: failure.message } : failure;
      render();
      if (held && mine === cancelling) {
        focusKey(el.list, `invite-keep ${mine.id}`);
      }
      await reload();
      return;
    }
    if (mine === cancelling) {
      cancelling = null;
    }
    el.saved.textContent = failure ? GONE : "Invite cancelled.";
    if (listing) {
      show({ ...listing, invites: invites().filter((invite) => invite.id !== mine.id) });
    }
    render();
    if (held) {
      (failure || !el.give.offsetParent ? el.title : el.give).focus();
    }
    await reload();
  }

  return { read, clear, reset, leave, offer, create, showMessage };
}
