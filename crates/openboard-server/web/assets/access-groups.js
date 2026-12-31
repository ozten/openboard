export const VERBS = [
  "read",
  "post",
  "react",
  "label",
  "attach",
  "create",
  "task.create",
  "task.claim",
  "task.manage",
  "approve",
  "sync.import",
  "sync.export",
  "grant.manage",
  "integrate.manage",
  "audit.read",
  "export",
  "delete",
];

const TAKE_PART = ["read", "post", "react", "label"];
const WORK = [...TAKE_PART, "task.claim"];
export const PRESETS = [
  ["No access", []],
  ["Read only", ["read"]],
  ["Take part", TAKE_PART],
  ["Work on tasks", WORK],
  ["Lead", [...WORK, "create", "task.create", "task.manage"]],
  ["Manage", VERBS],
];

const GROUPS = { people: "All people", agents: "All agents", services: "All services", everyone: "Everyone" };
export const GROUP_OF = { person: "people", agent: "agents", service: "services" };

export function verbList(text) {
  if (text === "none") {
    return [];
  }
  return text === "all" ? [...VERBS] : text.split(",");
}

export function presetName(text) {
  const held = new Set(verbList(text));
  const preset = PRESETS.find(([, verbs]) => verbs.length === held.size && verbs.every((verb) => held.has(verb)));
  return preset ? preset[0] : "Custom";
}

export function verbsText(text) {
  return presetName(text) === "Manage" ? "every permission" : verbList(text).join(", ");
}

export function verdictText(principal, verbs, channel) {
  const held = verbList(verbs);
  if (held.length === 0) {
    return `${principal} has no access to ${channel}`;
  }
  const can = presetName(verbs) === "Manage" ? "do everything" : held.join(", ");
  return `${principal} can ${can} in ${channel}`;
}

export function slashText(name) {
  const slash = name.indexOf("/");
  if (slash <= 0) {
    return null;
  }
  const base = name.slice(0, slash);
  return base.includes("@")
    ? `${name} is ${base}'s agent. It can do at most what ${base} can, and its token may allow less.`
    : `Type the agent's name without the profile, ${base}.`;
}

export function whoText(grantee) {
  return Object.hasOwn(GROUPS, grantee) ? GROUPS[grantee] : grantee;
}

export function patternTitle(pattern) {
  if (pattern === "*") {
    return "Whole board";
  }
  return pattern.endsWith("/") ? `${pattern.slice(0, -1)} and everything under it` : `${pattern} only`;
}

function comparePatterns(a, b) {
  if (a === "*" || b === "*") {
    return (a === "*" ? 0 : 1) - (b === "*" ? 0 : 1);
  }
  const left = a.replace(/\/$/, "").split("/");
  const right = b.replace(/\/$/, "").split("/");
  for (let index = 0; index < Math.min(left.length, right.length); index += 1) {
    if (left[index] !== right[index]) {
      return left[index] < right[index] ? -1 : 1;
    }
  }
  return left.length - right.length || Number(b.endsWith("/")) - Number(a.endsWith("/"));
}

export function groupGrants(grants) {
  const groups = new Map();
  for (const grant of grants) {
    if (!groups.has(grant.pattern)) {
      groups.set(grant.pattern, []);
    }
    groups.get(grant.pattern).push(grant);
  }
  return [...groups.keys()]
    .sort(comparePatterns)
    .map((pattern) => ({ pattern, title: patternTitle(pattern), grants: groups.get(pattern) }));
}

export function managesBoard(grants, actor) {
  return grants.some(
    (grant) =>
      grant.pattern === "*" &&
      !grant.expired &&
      (grant.grantee === actor.handle || grant.grantee === GROUP_OF[actor.kind]) &&
      verbList(grant.verbs).includes("grant.manage"),
  );
}
