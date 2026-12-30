// The Private choice of the thread form: the channel is made private first,
// and the message is posted only into a channel known to be private.

import * as api from "./api.js";
import { verbList } from "./access-groups.js";

/**
 * Whether `grants` show that `channel` is closed to everyone and owned by
 * `handle`, as making it private leaves it.
 */
export function ownsPrivate(grants, channel, handle) {
  const there = grants.filter((grant) => grant.pattern === `${channel}/` && !grant.expired);
  return (
    there.some((grant) => grant.grantee === "everyone" && grant.verbs === "none") &&
    there.some(
      (grant) => grant.grantee === handle && grant.created_by === handle && verbList(grant.verbs).includes("grant.manage"),
    )
  );
}

const failure = (message, next) => Object.assign(new Error(message), { next });

export function createPrivateChoice({ getBoard, getChannels, getSession, onMade }) {
  const byId = (id) => document.getElementById(id);
  const el = {
    channel: byId("new-thread-channel"),
    field: byId("new-thread-private-field"),
    box: byId("new-thread-private"),
    note: byId("new-thread-private-note"),
    drop: byId("new-thread-private-drop"),
  };
  /** What the person asked for, whatever the box can show. */
  let wanted = false;
  /** By board and channel: "made", or "unknown" when the answer was lost. */
  const attempts = new Map();

  const keyOf = (board, channel) => `${board}\n${channel}`;
  const offered = () => getSession()?.mode === "network";

  function standing() {
    const channel = el.channel.value.trim();
    const attempt = attempts.get(keyOf(getBoard(), channel));
    const taken = !attempt && getChannels().some((other) => other.path === channel);
    return { channel, attempt, taken };
  }

  function render() {
    el.field.hidden = !offered();
    const { channel, attempt, taken } = standing();
    el.box.disabled = taken || Boolean(attempt);
    el.box.checked = Boolean(attempt) || (wanted && !taken);
    let note = "";
    if (attempt === "made") {
      note = `The private channel ${channel} was created. Post thread sends your message there.`;
    } else if (taken) {
      note = `${channel} already exists, so it cannot be made private.`;
      note += wanted ? " You asked for a private channel, so nothing is posted there." : "";
    } else if (el.box.checked) {
      note =
        "Only you and your agents can use it until others are given access. " +
        "Someone who manages access to a wider part of the board can do that; " +
        "if they let themselves in, the board posts a notice in the channel.";
    }
    el.note.textContent = note;
    el.drop.hidden = !(taken && wanted);
  }

  async function isPrivate(board, channel) {
    let grants;
    try {
      ({ grants } = await api.listGrants(board));
    } catch (error) {
      if (error.transient) {
        throw failure(`Could not check that ${channel} is private, so the message was not posted.`, error.message);
      }
      return false;
    }
    return ownsPrivate(grants, channel, getSession().actor.handle);
  }

  /** Returns once `channel` is known to be private, making it if need be. */
  async function secure(board, channel) {
    const key = keyOf(board, channel);
    const attempt = attempts.get(key);
    if (attempt && (await isPrivate(board, channel))) {
      attempts.set(key, "made");
      return;
    }
    if (attempt === "made") {
      attempts.delete(key);
      throw failure(`${channel} is no longer known to be private, so the message was not posted.`);
    }
    try {
      await api.createChannel(board, { path: channel, private: true });
    } catch (error) {
      const lost = error.transient && error.status !== 429;
      if (lost) {
        attempts.set(key, "unknown");
      }
      if (!((lost || attempt) && (await isPrivate(board, channel)))) {
        if (lost) {
          throw failure(
            `The board did not confirm that ${channel} was created private, so the message was not posted.`,
            "Post thread checks again.",
          );
        }
        attempts.delete(key);
        throw failure(`The private channel was not created: ${error.message}`, error.next);
      }
    }
    attempts.set(key, "made");
  }

  el.box.addEventListener("change", () => {
    wanted = el.box.checked;
    render();
  });
  el.drop.addEventListener("click", () => {
    wanted = false;
    render();
    el.channel.focus();
  });
  el.channel.addEventListener("input", render);

  return {
    render,
    /** Whether the message is meant for a private channel. */
    wanted: () => offered() && (wanted || Boolean(standing().attempt)),
    /** True, with the way out focused, when posting would not be private. */
    refuses() {
      render();
      if (el.drop.hidden) {
        return false;
      }
      el.drop.focus();
      return true;
    },
    /** Makes the channel private, then runs `post`. */
    async post(board, channel, post) {
      try {
        await secure(board, channel);
      } finally {
        if (attempts.has(keyOf(board, channel))) {
          onMade();
        }
        render();
      }
      let posted;
      try {
        posted = await post();
      } catch (error) {
        throw failure(
          `The private channel ${channel} exists, but the message was not posted: ${error.message}`,
          error.next,
        );
      }
      attempts.delete(keyOf(board, channel));
      wanted = false;
      render();
      return posted;
    },
    reset() {
      wanted = false;
      attempts.clear();
      render();
    },
  };
}
