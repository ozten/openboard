// The task claims this browser tab holds. They are kept in sessionStorage
// too, so a reload keeps them, and renewed until settled or lost.

import * as api from "./api.js";

const STORE_KEY = "openboard.claims";
const RENEW_EVERY_MS = 60000;
const RELEASE_LIMIT_MS = 3000;
const CLAIM_ENDED = ["claim_lost", "claim_not_held"];
const RENEWAL_IMPOSSIBLE = [...CLAIM_ENDED, "thread_not_found", "not_found", "forbidden"];

const keyOf = (board, id) => `${board}\n${id}`;

function stored() {
  try {
    return JSON.parse(sessionStorage.getItem(STORE_KEY)) || [];
  } catch {
    return [];
  }
}

export function createClaims({ getActorId, onChange }) {
  const held = new Map(stored().map((entry) => [keyOf(entry.board, entry.id), entry]));
  const lost = new Set();
  const renewing = new WeakSet();
  const settling = new WeakSet();
  let timer = null;
  let startedFor = null;

  function save() {
    try {
      if (held.size) {
        sessionStorage.setItem(STORE_KEY, JSON.stringify([...held.values()]));
      } else {
        sessionStorage.removeItem(STORE_KEY);
      }
    } catch {
      // Without storage the claims last as long as the page.
    }
    if (!held.size) {
      clearInterval(timer);
      timer = null;
    } else if (timer === null) {
      timer = setInterval(renewAll, RENEW_EVERY_MS);
    }
  }

  const isCurrent = (entry) => held.get(keyOf(entry.board, entry.id)) === entry && entry.actorId === getActorId();

  function peek(board, id) {
    const entry = held.get(keyOf(board, id));
    return entry && entry.actorId === getActorId() ? entry : null;
  }

  function get(board, id, epoch) {
    const entry = peek(board, id);
    return entry && entry.epoch === epoch ? entry : null;
  }

  function take(board, claim) {
    const actorId = getActorId();
    if (!actorId) {
      return;
    }
    const { epoch, token, until, lease_secs } = claim;
    const id = claim.task.id;
    held.set(keyOf(board, id), { board, id, epoch, token, until, lease_secs, actorId });
    lost.delete(keyOf(board, id));
    save();
  }

  function forget(board, id) {
    held.delete(keyOf(board, id));
    save();
  }

  function end({ board, id }) {
    lost.add(keyOf(board, id));
    forget(board, id);
    onChange({ board, id, lost: true });
  }

  async function renewEntry(entry) {
    if (!isCurrent(entry) || renewing.has(entry) || settling.has(entry)) {
      return;
    }
    renewing.add(entry);
    const { board, id, epoch, token } = entry;
    try {
      const claim = await api.taskAction(board, id, "renew", { epoch, token });
      if (isCurrent(entry) && !settling.has(entry)) {
        entry.token = claim.token;
        entry.until = claim.until;
        save();
        onChange({ board, id });
      }
    } catch (error) {
      if (isCurrent(entry) && !settling.has(entry) && RENEWAL_IMPOSSIBLE.includes(error.code)) {
        end(entry);
      }
    } finally {
      renewing.delete(entry);
    }
  }

  function renew(board, id) {
    const entry = peek(board, id);
    return entry ? renewEntry(entry) : Promise.resolve();
  }

  function renewAll() {
    return Promise.all([...held.values()].map(renewEntry));
  }

  /** Runs `write`, which ends the claim, with its `{ epoch, token }`. */
  async function settle(board, id, write) {
    const entry = peek(board, id);
    if (!entry) {
      throw new api.ApiError(409, { code: "claim_lost", message: "Your claim on this task ended." }, null);
    }
    settling.add(entry);
    try {
      await write({ epoch: entry.epoch, token: entry.token });
      if (isCurrent(entry)) {
        forget(board, id);
      }
    } catch (error) {
      if (isCurrent(entry) && CLAIM_ENDED.includes(error.code)) {
        end(entry);
      }
      throw error;
    } finally {
      settling.delete(entry);
    }
  }

  async function releaseAll() {
    const releases = [...held.values()]
      .filter(isCurrent)
      .map(({ board, id }) =>
        settle(board, id, (proof) => api.taskAction(board, id, "release", proof)).catch(() => {}),
      );
    let limit;
    await Promise.race([
      Promise.all(releases),
      new Promise((resolve) => {
        limit = setTimeout(resolve, RELEASE_LIMIT_MS);
      }),
    ]);
    clearTimeout(limit);
  }

  /** Takes up the claims of whoever is signed in now, and drops anyone else's. */
  function start() {
    const actorId = getActorId();
    if (startedFor !== actorId) {
      startedFor = actorId;
      lost.clear();
    }
    for (const [key, entry] of held) {
      if (entry.actorId !== actorId) {
        held.delete(key);
      }
    }
    save();
    renewAll();
  }

  function reset() {
    held.clear();
    lost.clear();
    save();
  }

  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) {
      renewAll();
    }
  });
  window.addEventListener("online", renewAll);

  return {
    take,
    get,
    peek,
    forget,
    settle,
    renew,
    renewAll,
    releaseAll,
    start,
    reset,
    isLost: (board, id) => lost.has(keyOf(board, id)),
    clearLost: (board, id) => lost.delete(keyOf(board, id)),
  };
}
