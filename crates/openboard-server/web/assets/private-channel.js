// The Private choice of the thread form: the channel is made private first,
// and the message is posted only into a channel known to be private.

import { canText } from "./access-history.js";
import { patternTitle, verbList, whoText } from "./access-groups.js";
import * as api from "./api.js";
import { setText } from "./dom.js";

/**
 * What `grants` show about `channel`. `known`: it is closed to everyone and
 * owned by `handle`, as making it private leaves it. `others`: the grants
 * there that give anything to anyone else.
 */
export function privacy(grants, channel, handle) {
  const here = grants.filter((grant) => !grant.expired && [channel, `${channel}/`].includes(grant.pattern));
  const under = here.filter((grant) => grant.pattern === `${channel}/`);
  const known =
    under.some((grant) => grant.grantee === "everyone" && grant.verbs === "none") &&
    under.some(
      (grant) => grant.grantee === handle && grant.created_by === handle && verbList(grant.verbs).includes("grant.manage"),
    );
  return { known, others: here.filter((grant) => grant.grantee !== handle && grant.verbs !== "none") };
}

/** Stands for the access of others, to tell whether it is still the same. */
const signature = (others) =>
  JSON.stringify(others.map((grant) => [grant.pattern, grant.grantee, grant.verbs, grant.expires_at]).sort());

const accessText = (grant) => `${whoText(grant.grantee)}: ${canText(grant.verbs)} (${patternTitle(grant.pattern)})`;

const failure = (message, next) => Object.assign(new Error(message), { next });

export function createPrivateChoice({ getBoard, getChannels, getSession, onMade }) {
  const byId = (id) => document.getElementById(id);
  const el = {
    channel: byId("new-thread-channel"),
    field: byId("new-thread-private-field"),
    box: byId("new-thread-private"),
    note: byId("new-thread-private-note"),
    anyway: byId("new-thread-private-anyway"),
    drop: byId("new-thread-private-drop"),
  };
  /** The box as the person last left it, carried to the channel being typed. */
  let wanted = false;
  /**
   * By board and channel, every channel a private message was meant for.
   * `attempt` is null before the board was asked to make it, then "unknown",
   * "made", "open" (others have access) or "gone" (no longer private).
   */
  const records = new Map();

  const keyOf = (board, channel) => `${board}\n${channel}`;
  const offered = () => getSession()?.mode === "network";

  function recordOf(board, channel) {
    const key = keyOf(board, channel);
    if (!records.has(key)) {
      records.set(key, { attempt: null, others: [], shown: null, accepted: null });
    }
    return records.get(key);
  }

  function standing() {
    const channel = el.channel.value.trim();
    const record = records.get(keyOf(getBoard(), channel));
    const attempt = record?.attempt;
    const taken = !attempt && getChannels().some((other) => other.path === channel);
    return { channel, record, attempt, taken, asked: wanted || Boolean(record) };
  }

  function noteFor({ channel, record, attempt, taken, asked }) {
    if (attempt === "made") {
      return `The private channel ${channel} was created. Post thread sends your message there.`;
    }
    if (attempt === "unknown") {
      return `The board has not confirmed that ${channel} was created private. Post thread checks again.`;
    }
    if (attempt === "gone") {
      return `${channel} is no longer known to be private, so nothing is posted there.`;
    }
    if (attempt === "open") {
      return `Others have access to ${channel} now. ${record.others.map(accessText).join("; ")}.`;
    }
    if (taken) {
      const refused = asked ? " You asked for a private channel, so nothing is posted there." : "";
      return `${channel} already exists, so it cannot be made private.${refused}`;
    }
    return asked
      ? "Only you and your agents can use it until others are given access. " +
          "Someone who manages a wider part of the board, or the operator, can do that; " +
          "the board posts a notice in the channel when a manager lets themselves in."
      : "";
  }

  function render() {
    const now = standing();
    const { attempt, taken, asked } = now;
    const held = document.activeElement;
    el.field.hidden = !offered();
    el.box.disabled = taken || Boolean(attempt);
    el.box.checked = Boolean(attempt) || (!taken && asked);
    setText(el.note, noteFor(now));
    el.anyway.hidden = attempt !== "open";
    el.drop.hidden = !((taken && asked) || attempt === "gone");
    if ([el.box, el.anyway, el.drop].includes(held) && (held.disabled || held.hidden)) {
      el.channel.focus();
    }
  }

  async function read(board, channel) {
    let grants;
    try {
      ({ grants } = await api.listGrants(board));
    } catch (error) {
      if (error.transient) {
        throw failure(`Could not check that ${channel} is private, so the message was not posted.`, error.message);
      }
      return { known: false, others: [] };
    }
    return privacy(grants, channel, getSession().actor.handle);
  }

  /** Lets a channel known to be private through, if who else has access was accepted. */
  function admit(record, { others }, channel, accepted) {
    const shown = signature(others);
    Object.assign(record, { attempt: others.length > 0 ? "open" : "made", others, shown });
    if (others.length > 0 && accepted !== shown) {
      throw failure(`Others have access to ${channel} now, so the message was not posted.`);
    }
  }

  /** Returns once `channel` may be posted to as private, making it if need be. */
  async function secure(board, channel, accepted) {
    const record = recordOf(board, channel);
    if (record.attempt) {
      const found = await read(board, channel);
      if (found.known) {
        return admit(record, found, channel, accepted);
      }
      if (record.attempt !== "unknown") {
        record.attempt = "gone";
        throw failure(`${channel} is no longer known to be private, so the message was not posted.`);
      }
    }
    try {
      await api.createChannel(board, { path: channel, private: true });
    } catch (error) {
      const unsure = error.transient || record.attempt === "unknown";
      if (error.transient) {
        record.attempt = "unknown";
      }
      if (unsure) {
        const found = await read(board, channel);
        if (found.known) {
          return admit(record, found, channel, accepted);
        }
      }
      if (error.transient) {
        throw failure(
          `The board did not confirm that ${channel} was created private, so the message was not posted.`,
          error.message,
        );
      }
      record.attempt = null;
      throw failure(`The private channel was not created: ${error.message}`, error.next);
    }
    // Posted to at once: nobody else has had time to matter.
    record.attempt = "made";
  }

  function giveUp() {
    wanted = false;
    records.delete(keyOf(getBoard(), el.channel.value.trim()));
    render();
  }

  el.box.addEventListener("change", () => {
    if (!el.box.checked) {
      return giveUp();
    }
    wanted = true;
    const channel = el.channel.value.trim();
    if (channel) {
      recordOf(getBoard(), channel);
    }
    render();
  });
  el.drop.addEventListener("click", () => {
    giveUp();
    el.channel.focus();
  });
  el.anyway.addEventListener("click", () => {
    const { record } = standing();
    record.accepted = record.shown;
    el.box.form.requestSubmit();
    // For that submit alone, also when it never got as far as posting.
    record.accepted = null;
  });
  el.channel.addEventListener("input", render);
  el.channel.addEventListener("change", () => {
    const { channel } = standing();
    if (wanted && channel) {
      recordOf(getBoard(), channel);
    }
  });

  return {
    render,
    /** Whether the message is meant for a private channel. */
    wanted: () => offered() && standing().asked,
    /** True, with the way out focused, when posting would not be private. */
    refuses() {
      render();
      const { taken, asked } = standing();
      if (!(offered() && taken && asked)) {
        return false;
      }
      el.drop.focus();
      return true;
    },
    /** Makes the channel private, then runs `post`. */
    async post(board, channel, post) {
      const record = recordOf(board, channel);
      const { accepted } = record;
      record.accepted = null;
      try {
        await secure(board, channel, accepted);
      } finally {
        if (records.get(keyOf(board, channel))?.attempt) {
          onMade();
        }
        render();
      }
      let posted;
      try {
        posted = await post();
      } catch (error) {
        const kind = record.attempt === "open" ? "channel" : "private channel";
        throw failure(
          `The ${kind} ${channel} exists, but the message was not posted: ${error.message}`,
          error.next,
        );
      }
      records.delete(keyOf(board, channel));
      wanted = false;
      render();
      return posted;
    },
    reset() {
      wanted = false;
      records.clear();
      render();
    },
  };
}
