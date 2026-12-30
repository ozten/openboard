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
  return GROUP_IDS.includes(who) ? `${who} with no grant of their own` : who;
}

function canText(verbs) {
  return verbList(verbs).length === 0 ? "nothing" : verbsText(verbs);
}

export function effectText({ who, pattern, before, after }) {
  const subject = subjectText(who);
  const now = `${placeText(pattern)}, ${subject} can now: ${canText(before)}.`;
  const same = verbList(before).sort().join() === verbList(after).sort().join();
  return same ? `${now} This changes nothing for ${subject} there.` : `${now} After this change: ${canText(after)}.`;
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

export function warningTexts(preview) {
  const restore = "Only the operator can restore it, on the server.";
  return [
    preview.loses_manage && `You will no longer be able to manage access there. ${restore}`,
    preview.leaves_unmanaged && `Nobody will manage the whole board. ${restore}`,
    preview.opens_reading && "A notice naming you will be posted in the channels you open.",
  ].filter(Boolean);
}
