import { PRESETS, VERBS, slashText, verbList, verbsText, whoText } from "./access-groups.js";

const DAY = 24 * 3600;
const GROUP_IDS = ["people", "agents", "services", "everyone"];

export const GROUP_CHOICES = GROUP_IDS.map(whoText);
export const CUSTOM = "Custom";
export const UNTIL = [
  ["none", "No end date"],
  ["1", "1 day"],
  ["7", "7 days"],
  ["30", "30 days"],
  ["90", "90 days"],
];
export const KEEP = ["keep", "Keep the current end date"];

export function granteeOf(text) {
  const name = text.trim();
  const group = GROUP_IDS.find((id) => whoText(id).toLowerCase() === name.toLowerCase());
  return group || name;
}

/** `{ pattern }`, `{ problem }`, or null while the channel is missing. */
export function patternFor(where, channel) {
  if (where === "board") {
    return { pattern: "*" };
  }
  const path = channel.trim().replace(/\/+$/, "");
  if (!path) {
    return null;
  }
  if (path === "*") {
    return { problem: "Choose Whole board to cover every channel." };
  }
  return { pattern: where === "subtree" ? `${path}/` : path };
}

export function presetVerbs(name) {
  const preset = PRESETS.find(([title]) => title === name);
  return preset ? preset[1] : [];
}

export function verbsFor(can, checked) {
  const verbs = can === CUSTOM ? checked : presetVerbs(can);
  if (verbs.length === 0) {
    return can === CUSTOM ? null : "none";
  }
  return verbs.length === VERBS.length ? "all" : verbs.join(",");
}

function lasting(until) {
  return until === "none" || until === "keep" ? {} : { expires_in_secs: Number(until) * DAY };
}

/**
 * What the form asks for: `{ operation }` as the preview route takes it,
 * `{ problem }` to show, or null while the form is incomplete.
 */
export function draftOperation({ id, who, where, channel, can, checked, until }) {
  const verbs = verbsFor(can, checked);
  if (id) {
    const ending = until === "none" ? { no_expiry: true } : lasting(until);
    return verbs === null ? null : { operation: { change: { id, verbs, ...ending } } };
  }
  const grantee = granteeOf(who);
  const instead = slashText(grantee);
  if (instead) {
    return { problem: instead };
  }
  const place = patternFor(where, channel);
  if (place && place.problem) {
    return place;
  }
  if (!grantee || !place || verbs === null) {
    return null;
  }
  return { operation: { add: { pattern: place.pattern, grantee, verbs, ...lasting(until) } } };
}

export function activeGrantFor(grants, grantee, pattern) {
  const name = grantee.toLowerCase();
  return grants.find((grant) => !grant.expired && grant.pattern === pattern && grant.grantee.toLowerCase() === name);
}

function placeText(pattern) {
  if (pattern === "*") {
    return "On the whole board";
  }
  return pattern.endsWith("/") ? `In ${pattern.slice(0, -1)} and everything under it` : `In ${pattern} only`;
}

function subjectText(who) {
  return GROUP_IDS.includes(who) ? `${who} with no grant of their own that reaches there` : who;
}

function canText(verbs) {
  return verbList(verbs).length === 0 ? "nothing" : verbsText(verbs);
}

export function differs({ before, after }) {
  return verbList(before).sort().join() !== verbList(after).sort().join();
}

const exception = (varies) => (varies ? ", except where a narrower grant applies" : "");

function outcomeText(effect) {
  const { before, after, varies } = effect;
  const outcome = differs(effect) ? `goes from ${canText(before)} to ${canText(after)}` : `keeps ${canText(after)}`;
  return `${outcome}${exception(varies)}`;
}

/** `until` says what a difference that is not there yet waits for. */
export function effectText(effect, until = null) {
  const { who, pattern, before, after, varies } = effect;
  const subject = subjectText(who);
  const now = `${placeText(pattern)}, ${subject} can now: ${canText(before)}.`;
  const them = GROUP_IDS.includes(who) ? "them" : who;
  if (differs(effect) || varies) {
    return `${now} After this change: ${canText(after)}${exception(varies)}.`;
  }
  return until
    ? `${now} No difference for ${them} there until ${until}.`
    : `${now} This changes nothing for ${them} there.`;
}

export function endingEffectText(effect) {
  return `${placeText(effect.pattern)}, ${subjectText(effect.who)} ${outcomeText(effect)}.`;
}

/** A difference that starts on `date`. */
export function datedEffectText(effect, date) {
  const { who, pattern, before, after, varies } = effect;
  const place = placeText(pattern);
  const where = `${place[0].toLowerCase()}${place.slice(1)}, ${subjectText(who)}`;
  const can = `From ${date}: ${where} can: ${canText(after)}${exception(varies)}`;
  return differs(effect) ? `${can}. Without this change: ${canText(before)}.` : `${can}, with or without this change.`;
}

export function moreText(who) {
  return `More changes follow for ${who} after that.`;
}

export function endingText({ change: altered }) {
  if (!altered) {
    return null;
  }
  if (altered.expires_in_secs) {
    const days = altered.expires_in_secs / DAY;
    return `The grant will end ${days} day${days === 1 ? "" : "s"} after you save.`;
  }
  return altered.no_expiry ? "The grant will have no end date." : null;
}

const manages = (verbs) => verbList(verbs).includes("grant.manage");

/**
 * When a change that leaves the whole board unmanaged does so: null for at
 * once, and otherwise how the warning begins. `grants` are those before the
 * change, and `date` words a moment.
 */
export function lockoutStart({ change, remove }, { effects }, grants, date) {
  const id = change ? change.id : remove && remove.id;
  const others = grants.some(
    (grant) =>
      grant.id !== id && grant.pattern === "*" && grant.grantee !== "everyone" && !grant.expired && manages(grant.verbs),
  );
  if (!others && !(change && manages(change.verbs))) {
    return null;
  }
  const dated = !others && effects.find((effect) => effect.until && manages(effect.before));
  return dated ? `From ${date(dated.until)}` : "Once the grant ends";
}

/** What must be typed to confirm is the board's name. */
export function namesBoard(typed, board) {
  return typed.trim() === board;
}

export function warningTexts(preview, start = null) {
  const nobody = start ? `${start}, nobody` : "Nobody";
  const restore = preview.leaves_unmanaged
    ? ""
    : " Someone else who manages access there, or the operator, can restore it.";
  return [
    preview.loses_manage && `You will no longer be able to manage access there.${restore}`,
    preview.leaves_unmanaged &&
      `${nobody} will manage the whole board. Only the operator can restore a manager, with \`openboard admin grant\` on the server.`,
    preview.loses_read && "You will no longer be able to read there.",
    preview.opens_reading && "A notice naming you will be posted in the channels you open.",
  ].filter(Boolean);
}
