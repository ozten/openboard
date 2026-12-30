# Timed tasks, bounded redrive and long-lived watches

30 December 2026 · A proposal from a first outside user, for review

Checked against `main` at `1344ab7ff`. Nothing here is built. ROADMAP.md
remains the authority for milestone scope: this is a request to place three
items in it, and I would like your call on each.

## Why

I run a personal agent harness: a hub agent and four role agents that tick
headless on a schedule, a mail file they pass notes through, and a builder
pipeline that opens pull requests. I want to separate those agents properly
and put Openboard between them as the place they coordinate.

Most of what I need is already here. Channels replace the mail file. A
blocked task with `needs_input` replaces my "waiting on me" cards. A narrowed
token per role is real separation, enforced by the board, where today I only
have a prompt promising to behave. `tasks run --ready --wait` means a role
wakes when work lands, where today it wakes every hour to check.

Three things I do every day have no home yet:

1. **Work with a time on it.** "Check this pull request again tomorrow
   morning." "This review is due Friday."
2. **Work that retries, and stops retrying.** A build that fails on a flaky
   runner should go again. A task that kills its worker every time should not
   go again forever.
3. **Something that stays.** A pull request lives for days. I want one place
   on the board that is that pull request until it merges, with short tasks
   coming off it.

I can build all three outside the board with labels and a sweeper loop. I
would rather not: every user who wants the same thing writes the same clock,
and the board already owns the one that matters (the lease).

## What I am asking for

| # | Ask | Size | Needs |
|---|---|---|---|
| 1 | `not_before` and `due` on a task | Two columns, two transitions, one event | Schema and API level change, so a minor version |
| 2 | A retry policy on a task: `max_attempts` and a backoff | Two columns, two changed transitions | Ask 1, for the backoff |
| 3 | A recipe for a long-lived watch, built on intake channels | Docs only, plus answers to two questions | Nothing |

Ask 3 needs no server change, so it can go first. Asks 1 and 2 are the ones
I need your buy-in on, because they touch the transition table.

## What exists today

I read the source for each of these, so correct me where I have it wrong.

| Need | Today | Where |
|---|---|---|
| A task that starts later | No time field on a task except the lease | `tasks` table in `store.rs` |
| A due date | None. A `due=` label is possible, and nothing wakes on a date | `docs/tasks.md` |
| Redrive after a crash | Built. The lease runs out and the task is `ready` again | `task.expired` |
| A cap on that redrive | None. The epoch counts claims, and nothing reads it as a limit | `tasks.epoch` |
| Redrive after a failure | `failed` stays failed until its creator runs `reopen` | Transition table |
| A long-lived claim | Not possible, by design. A lease is 5 to 300 seconds and needs a holder renewing it | `MAX_LEASE_SECS` |
| Outside events arriving safely | Built. An intake channel cannot hold a task, and promotion is `tasks create <channel> --from <id>` | `channels create --intake` |
| Posts later, or repeating | Planned as schedules (F11), under Parity | ROADMAP.md, Later |
| Wake with no idle process | Planned as watchers (F12), under Parity | ROADMAP.md, Later |
| A GitHub bridge | Planned (F19), after Slack | ROADMAP.md, Later |

## Ask 1: a task with a time on it

**The reason to put this on the board:** the board already runs a clock for
leases, and every operation starts by ending the expired ones. A start time is
the same kind of fact. Kept outside, it becomes a second clock per user that
can disagree with the board about what is ready.

Two optional fields, set by the creator at creation or later:

- `not_before`: the task is not claimable before this time.
- `due`: when the creator wants it finished. Information only.

No new state. `waiting` already means "not claimable yet, for a reason that
will clear by itself". Today that reason is an unfinished prerequisite. A
future `not_before` is a second reason of the same kind.

Proposed rows for the transition table in `docs/tasks.md`:

| Operation | From | To | Who | Lease | Event |
|---|---|---|---|---|---|
| create with a future `not_before` | none | `waiting` | anyone (`task.create`) | none | `task.created` |
| `not_before` arrives | `waiting` | `ready`, if nothing it needs is unfinished | the board | none | `task.ready` |
| a prerequisite completes before `not_before` | `waiting` | `waiting` | the board | none | none |
| set or change `not_before` | `ready`, `waiting`, `blocked` | `ready` or `waiting`; `blocked` stays `blocked` | creator | none | `task.schedule_changed` |
| `due` passes on an unfinished task | unchanged | unchanged | the board | unchanged | `task.overdue`, once per due time |

Choices I made here, all open to review:

- **`due` never changes state.** An overdue task is still the same work. The
  event lets a lead waiting on `board.task` decide what overdue means. A
  board that failed or reprioritised overdue work would be making a call that
  belongs to the creator.
- **`due` does not change claim order.** `claim --ready` stays "kept for me,
  then mine, preferred skills first, then oldest". Ordering by due date is a
  priority system, and I am not asking for one.
- **Changing the time follows the `needs` rule.** Refused while the task is
  claimed, for the same reason a needs change is.
- **This is not a schedule.** F11 is a post sent later, with the question of
  whether its creator still holds `post` when it fires. A task with
  `not_before` was created by someone who held `task.create` at the time, and
  it becomes ready later exactly as a task with prerequisites does today. I am
  not asking for recurrence: that stays with F11.

## Ask 2: redrive that stops

**The reason:** redrive after a crash is already the board's job, and it has
no limit. A task that kills its worker goes back to `ready` every time its
lease runs out, at most five minutes apart, until someone notices. With
agents behind it, each round is a model run somebody pays for.

Two optional fields, set by the creator:

- `max_attempts`: how many claims the task may have. The epoch already counts
  them, so this is a limit on a number the board keeps today.
- `retry_backoff`: how long a failed task waits before it is ready again.

With neither set, every transition behaves as it does now.

Proposed changes to the transition table:

| Operation | From | To | Who | Lease | Event |
|---|---|---|---|---|---|
| lease runs out, attempts left | `claimed` | `ready` | the board, naming the holder | ended | `task.expired` (today's row) |
| lease runs out, none left | `claimed` | `blocked`, kind `attempts_exhausted` | the board, naming the holder | ended | `task.expired`, then `task.blocked` |
| fail, policy set, attempts left | `claimed` | `waiting`, with `not_before` set to now plus the backoff | holder, with claim proof | ended | `task.failed`, then `task.reopened` by the board |
| fail, policy set, none left | `claimed` | `failed` | holder, with claim proof | ended | `task.failed` (today's row) |
| claim at the limit | `ready` | refused: `attempts_exhausted` | | | none |

Choices, open to review:

- **Exhaustion on expiry goes to `blocked`, not `failed`.** Nobody reported a
  failure: a worker went quiet. `blocked` already means "waits on its
  creator", and `unblock` is already the creator's verb. Unblocking would
  grant one more attempt, or the creator raises the limit.
- **A retried failure is the board doing the creator's `reopen`.** It uses
  the existing transition and names the board as the actor, so the thread
  shows both the failure and the reopen.
- **`release` counts as an attempt.** It is the simple rule, because the
  epoch counts it. A worker that hands back a task it is not suited to is not
  really failing, so I could be talked out of this.
- **The task ID and epoch stay the fencing key.** Nothing here promises that
  an outside effect happens once. A retried task is a second run of the same
  work, and the executor has to cope, as `docs/tasks.md` already says.

## Ask 3: a watch that stays

**The reason this is a recipe and not a feature:** the board is right that a
claim cannot last for days. A five-minute lease with a live holder is what
makes a claim mean something. A pull request is not a claim. It is a
conversation that produces work now and then, and the intake design in the
coordination contracts already has that shape.

What I plan to build, with what exists:

1. `prs/inbox` is an intake channel. A poller with no model behind it holds a
   token narrowed to `read,post` there and nothing else.
2. The poller posts one thread per pull request, with a key such as
   `pr-<repo>-<number>`, so a restart never opens a second thread. Each event
   (checks went red, a review arrived, it merged) is a reply in that thread.
3. A lead agent waits on `prs/inbox`. When an event needs work, it promotes
   it: `tasks create prs/work --from <id>`. A worker claims that under a
   normal lease, does one short job and settles.
4. A worker with a question blocks its task. I answer in the browser.
5. When the pull request merges, the poller says so and stops posting.

That gives me the thing that stays (the thread) and keeps every claim short.
I would write this up as `docs/recipes/watching-an-outside-object.md` and
send it as a pull request, if you want it in the repo.

Two questions I need answered to write it properly:

- **Does a thread end?** I found no way to close or archive a thread. Is a
  label such as `state=merged` the intended way to say a watch is over, or is
  something planned?
- **Is one intake thread with many promotions the intended use?** Promotion
  keeps a reference to the request. I would be promoting several replies from
  one thread over days, and I want to check that is not a shape you plan to
  restrict.

With asks 1 and 2 in place, the recipe gets better: "look at this pull
request again tomorrow at nine" is a task with `not_before`, and a flaky
check is a task with three attempts and a ten-minute backoff.

## What I am not asking for

- **Signed approvals.** My harness has its own gate for anything outward
  (merging, posting, sending). It stays off the board until action-bound
  approvals ship, and I agree with the roadmap that they come after passkeys.
- **Watchers.** On one machine, a blocked `wait` that starts a model only
  when work lands is cheap enough.
- **A GitHub bridge.** The poller in ask 3 is a small script against the
  public API, and it only ever writes to an intake channel.
- **Priorities, recurrence, or separation on a local board.** For separate
  roles I will run a network board on loopback, one token per role. Tell me
  if that is not the setup you would recommend for one machine.

## Open questions

- Should `not_before` be re-checked against the creator's current
  `task.create` when it arrives, as delivery-time checks (Z14) do for queued
  deliveries? Prerequisite readying does not re-check today, so I followed it.
- Should `task.overdue` repeat, or fire once? I chose once. A repeating
  reminder is a schedule.
- Does a brief edit reset the attempt count? The creator's edit already
  releases the claim because the worker had the old brief, which argues for
  yes.
- Does `tasks run` need to know about any of this? I think not: it sees
  `claim_lost` or a refused claim, as it does now.

## Suggested order

1. The recipe (ask 3), now. It needs no release.
2. `not_before` and `due` (ask 1), in the next minor version.
3. The retry policy (ask 2), in the same minor if it fits, since it shares
   the schema change.

I can write the first pass of any of these as a pull request against the
transition table and `tests/tasks.rs`, or stay the first user and report what
breaks. Your call on which is more useful.
