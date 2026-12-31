// Compile-only: `tsc -p test` checks that the typings fit typical use.
import { board, createTasksInChunks, type BoardEvent } from "../src/index.js";

async function worker(): Promise<void> {
  const team = board().as("worker-1");
  const claim = await team.tasks.claim({ channel: "build/", label: { role: "worker" }, wait: "10m" });
  if (claim) {
    await team.reply(claim.task.id, "on it");
    const advice: (string | undefined)[] = claim.warnings.map((warning) => warning.next);
    void advice;
    const renewed = await claim.renew("2m");
    const codes: string[] = (renewed.warnings ?? []).map((warning) => warning.code);
    void codes;
    const done = await claim.complete("tests pass");
    const state: string | undefined = done.task?.state;
    void state;
  }
  const lead = board({ profile: "lead" });
  const [fix] = await lead.tasks.createMany("build", [{ key: "fix", text: "fix it" }], { id: "p" });
  await lead.tasks.create("build", { text: "review", needs: [fix.id] });
  await createTasksInChunks(lead, "build", [{ text: "x" }]);
  const event: BoardEvent | null = await lead.wait({ label: "board.task=completed" }, { timeout: "30m" });
  void event;
  const roster = await lead.presence();
  const live: string[] = roster.principals.filter((p) => p.state === "live").map((p) => p.handle);
  void live;
  const declared = await lead.declare({
    name: "lead",
    version: "1",
    description: "Plans the work.",
    skills: [{ id: "planning", name: "Planning", description: "Splits work into tasks." }],
  });
  void declared.declared_at;
  const made = await lead.tasks.create("build", { text: "ship", requires: ["coding"], prefers: ["coding/rust"] });
  const unmet: string[] = made.warnings.map((warning) => warning.code);
  void unmet;
  await lead.tasks.list({ requires: "coding" });
  const later = await lead.tasks.create("build", { text: "check", notBefore: "30m", maxAttempts: 3 });
  const reasons: string[] = later.task.task?.waiting_for ?? [];
  void reasons;
  const tried: number = later.task.task?.attempts ?? 0;
  void tried;
  await lead.tasks.createMany("build", [{ text: "x", notBefore: "1h", maxAttempts: 2 }]);
  await lead.tasks.defer(later.task.id, "2h");
  await lead.tasks.defer(later.task.id, null);
  await lead.tasks.reopen(later.task.id, { notBefore: "10m" });
  await team.tasks.claim({ channel: "build", requires: "coding" });
  const { wanted, wanted_more } = await lead.skills();
  const more: boolean | undefined = wanted_more;
  void more;
  const missing: string[] = wanted.filter((skill) => skill.required).map((skill) => skill.id);
  void missing;
  const { agents } = await lead.agents();
  const skills: string[] = agents.flatMap((agent) => agent.manifest?.skills?.map((skill) => skill.id) ?? []);
  void skills;
  for await (const e of lead.events({ channel: "build" })) {
    void e.type;
  }
}
void worker;
