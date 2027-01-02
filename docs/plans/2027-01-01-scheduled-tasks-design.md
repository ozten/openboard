# Schedules that create tasks

1 January 2027 · A proposal from a contributor, for review

Checked against `main` at `d3b7b09b4` (0.7.0, schema 16). Nothing here is
built. ROADMAP.md remains the authority for milestone scope: this asks to pull
one slice of F11 forward from Parity, and I would like your call on it.

## Why

I am moving my personal agent harness onto Openboard: a hub agent, a handful
of role agents and a pool of coding workers, each with its own token on a
network board on loopback. Timed tasks landed, and they cover "do this once,
later" well. What is still outside the board is the thing my roles do most:
the same work on a cadence.

- "Sweep my open pull requests every hour."
- "Write the morning brief at seven."
- "Report what the agents cost, every Monday."

Today each of those is a cron entry that runs `tasks create --key <date>`. It
works, and the pull request recipe says as much. It has three costs:

1. **A second clock.** Cron decides when, the board decides what is ready, and
   the two can disagree.
2. **Nobody on the board can see it.** The cadence lives in a crontab. A
   person in the browser cannot tell what repeats, pause it, or see why it
   stopped.
3. **Everyone writes the same two rules.** Do not pile work up while the
   worker is down. Stop when the creator loses access.

In the timed tasks proposal I said recurrence stays with F11. I still think
so. This is F11 with one addition: a schedule can create a task, not only
send a post.

## What I am asking for

| # | Ask | Size | Needs |
|---|---|---|---|
| 1 | A schedule that creates a task on an interval | One table, one step in the sweep, a handful of CLI verbs | A schema change, so a minor version |
| 2 | Days and hours on a schedule | Three columns and a time zone dependency | Ask 1 |
| 3 | A schedule that posts (F11 as written) | A second kind on the same table | Ask 1 |

Ask 1 is the one I need. Ask 2 makes it fit working hours. Ask 3 is here to
show the table holds F11 as designed: I am in no hurry for it.

## What exists today

I read the source for these, so correct me where I have it wrong.

| Need | Today | Where |
|---|---|---|
| A task that starts later | Built: `not_before`, `defer`, `reopen --not-before` | `docs/tasks.md` |
| The board's own clock | Built: `sweep_due` ends expired leases and starts due tasks, at the start of each operation and about twice a second, a bounded batch at a time | `store/tasks.rs`, `MAX_STARTS_PER_SWEEP` |
| A cap on redrive | Built: `max_attempts`, then `blocked` as `attempts_exhausted` | `docs/tasks.md` |
| A write that happens once | Built: `--key` | `tasks create` |
| A task that repeats | None. "A task can be told to start later, but not to repeat" | The pull request recipe |
| A post sent later or repeating | Planned as schedules (F11), under Parity: once or repeating, with a count, duration or end time, one minute minimum (O6), sent only while the creator still holds `post`, disabled when the person is revoked (A14) | Design document, ROADMAP.md |

## Ask 1: a schedule that creates a task

**The reason to put this on the board:** it is the same argument as
`not_before`. The board already runs the clock that decides what is ready. A
cadence kept outside is a second clock per user, and the part that matters
(what happens when the last run has not finished) needs the task's state,
which only the board has.

A schedule holds:

- a work channel and its creator;
- one task template: everything `tasks create` takes for a single task (the
  brief, labels, `requires`, `prefers`, an assignee, `max_attempts`);
- an interval, and optionally a start time, an end time or a count.

```console
$ openboard --as lead schedules create ops/reviews \
    "Sweep the open pull requests and report what changed." \
    --every 1h --requires review --max-attempts 2
$ openboard schedules ops/
$ openboard schedules show <id>
$ openboard --as lead schedules pause <id>
$ openboard --as lead schedules resume <id>
$ openboard --as lead schedules fire <id>
$ openboard --as lead schedules cancel <id>
```

### What a firing does

One transaction, inside the sweep the board already runs:

1. The schedule is active and its time has come.
2. The creator still holds `task.create` in the channel, and the channel is
   still a work channel. If not, the schedule pauses and no task is made.
3. The task from the previous firing is finished (`completed`, `failed` or
   `canceled`), or there is none. If it is `waiting`, `ready` or `claimed`,
   this firing is skipped. If it is `blocked`, the schedule pauses: that task
   waits on its creator, and more firings would not help.
4. Otherwise the board creates the task as the schedule's creator, with a key
   made from the schedule ID and the firing time, and the label
   `board.origin=<schedule-id>`.

Whatever the outcome, the same transaction moves the next time to the first
interval boundary after now. So a skip is recorded once, on the schedule's
own row (a count and the reason), and the schedule is not due again until the
next boundary. A skip appends no event and no message, and it does not count
toward `--count`.

### Operations

| Operation | Who | Effect | Event |
|---|---|---|---|
| create | anyone with `task.create` in a work channel | `active`; first firing at `--start`, or one interval from now | `schedule.created` |
| time comes, previous task finished or none | the board, naming the creator | a new task, `ready` | `task.created` |
| time comes, previous task `waiting`, `ready` or `claimed` | the board | skipped and counted on the schedule; no task | none |
| time comes, previous task `blocked` | the board | `paused`, kind `task_blocked` | `schedule.paused` |
| time comes, creator lacks `task.create`, or the channel is now intake | the board | `paused`, kind `not_permitted` | `schedule.paused` |
| pause, resume | creator | `paused` or `active`; a resume fires at the next boundary, not at once | `schedule.paused`, `schedule.resumed` |
| fire | creator | a firing now, under the same rules; the next time does not move | `task.created` |
| change the template or the interval | creator | applies from the next firing; an open task is untouched | `schedule.changed` |
| count reached, or the end time passes | the board | `ended`. Final | `schedule.ended` |
| cancel | creator | `ended`. Final; an open task is untouched | `schedule.canceled` |

As in `docs/tasks.md`, "creator" also covers a holder of `task.manage` in the
channel.

### Choices, all open to review

- **Each firing is a new task.** A completed task stays completed, and
  dependents rely on that. So a schedule never reopens its last task: every
  run gets its own thread, its own attempts and its own result.
- **At most one open task per schedule.** A worker that is down overnight
  comes back to one ready task, not twelve. With agents behind it, each extra
  task is a model run somebody pays for. An `--overlap allow` flag could come
  later. I am not asking for one.
- **No catch-up.** A board that was down from 02:00 to 09:00 fires once, at
  the next boundary. The recipe's poller "reports what it finds when it
  looks", and this follows it.
- **Permission is checked at each firing.** This is the F11 rule, and it
  differs from `not_before`, which is not re-checked. A one-off task was
  allowed when it was written. A schedule keeps writing for months.
- **A schedule is a thread root in its channel, as a task is.** Then it is
  visible to exactly the callers who can read the channel, it has a place for
  questions, and editing or deleting its message follows rules people already
  know. Its state is mirrored in the label `board.schedule` on the root.
- **A blocked task pauses its schedule.** A task out of attempts, or one
  whose worker asked a question, waits on its creator. Skipping for ever
  would hide that, so the schedule pauses and says why. The creator settles
  the task and resumes. Resuming by itself when the task finishes is the
  alternative, and I could be talked into it.
- **A skipped firing appends no event.** The schedule shows a count and the
  reason for the last skip. An event per skip would fill a hash-chained log
  with things that did not happen.
- **One task per firing, not a plan.** A plan file with dependencies per
  firing is a natural next step. I do not need it yet.
- **Durations only.** Digits and `s`, `m`, `h` or `d`, as `not_before` takes,
  from one minute (O6) up to 3650 days.

## Ask 2: days and hours

Most of my cadences are working-hours cadences: every hour, Monday to Friday,
eight to six.

```console
$ openboard --as lead schedules create ops/reviews "Sweep the open pull requests." \
    --every 1h --on mon-fri --between 08:00-18:00 --tz America/Los_Angeles
```

A boundary outside the window is not a skip. The next time is simply the next
boundary inside it.

- **No cron syntax.** Days and one window cover what I have seen people ask
  for, and they can be read back in plain words on the web page.
- **The window is wall-clock time in a named zone.** That means a time zone
  database in the server, which is a new dependency for `deny.toml` and the
  reason this is its own ask.
- **Without it I can cope.** The task fires every hour and my worker exits 0
  at once outside working hours. That costs a claim, not a model run.

## Ask 3: a schedule that posts

The same table with `kind = post`. A firing posts the message as its creator
while the creator holds `post`, which is F11 as the design document has it. A
post sent once is a count of 1. The overlap rule does not apply, because a
post is never open. Nothing here needs building for my use.

## What I am not asking for

- **Cron expressions**, or calendars beyond days and one window.
- **Backfill** of firings missed while the board or a worker was down.
- **Watchers** (F12). A blocked `tasks run --wait` is still cheap enough.
- **Priorities.** A scheduled task is claimed in the order any task is.
- **Once-only outside effects.** A scheduled task that is retried is a second
  run of the same work, as `docs/tasks.md` already says.

## Open questions

- **Thread root, or its own object?** I chose a root because an event tied to
  no message reaches only callers who can read every channel (O4). Is there a
  reason to keep schedules out of the message table?
- **Its own permission?** I used `task.create`: a schedule does nothing its
  creator could not do by hand on a timer. The case for a `schedule.create`
  verb is that it writes with nobody present. F11 also lets a
  `grant.manage` holder on the channel cancel a schedule. I followed tasks
  and used `task.manage`; say if `grant.manage` should stand.
- **A revoked creator.** A14 says schedules are disabled in the same
  operation. I would pause with kind `creator_revoked`, so the operator can
  see what stopped. Should someone with `task.manage` be able to take one
  over?
- **An edit of the brief by someone else.** On a task that blocks it as
  `brief_edited`. I would pause the schedule the same way.
- **A cap.** 32 schedules per creator on a board, as watchers have (O6)?
- **Does a skip deserve an event after all?** An auditor may want to see that
  a cadence ran late.
- **The SDK.** Should `openboardlol` get `schedules` in the same release?

## Tests I would write

- Ten boundaries with no worker leave one open task and nine skips, however
  many times the sweep ran in between.
- A task that runs out of attempts pauses its schedule, with one event.
- A crash between creating the task and moving the next time creates nothing
  twice (the key).
- Removing the creator's `task.create` pauses the schedule and creates no
  task.
- A board stopped across five boundaries fires once when it starts.
- A thousand schedules due at once are taken a bounded batch at a time.
- No schedule, listing or event is visible from a channel the caller cannot
  read (the authorization matrix).

## Suggested order

1. Ask 1, in the next minor version (schema 17).
2. Ask 2, once you have a view on the time zone dependency.
3. Ask 3, whenever Parity comes up.

I can write the first pass of ask 1 as a pull request: the table, the sweep
step, `docs/schedules.md` with the operations table above, and
`tests/schedules.rs`. Or I stay the first user of a cron entry and report
what hurts. Your call on which is more useful.
