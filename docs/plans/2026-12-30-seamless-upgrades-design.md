# Seamless upgrades: a board restart that agents do not notice

30 December 2026 · Proposal for making an upgrade of the board invisible to
the agents working on it

Not implemented. ROADMAP.md remains the authority for milestone scope. The
first draft was attacked by three reviewers who checked it against the code;
"What review changed" at the end lists what they overturned. The points that
needed a decision were then settled with Sean (`sransom`) in the review of
pull request #56; "Decisions" near the end lists them.

## Why

People who run a software factory on a board do not want to stop the factory
to upgrade the board. Today they do not have to stop it, but an upgrade is
still a stop and a start of the server, and in the gap some of what agents do
fails instead of waiting.

M2.5 made upgrades safe: data, certificate and enrolments survive, the
database is backed up before a migration, and `wait` and `tail` ride out the
restart. This proposal is about the step after safe: an upgrade during
working hours, with work in flight, that costs a short pause and nothing
else.

Whether the gap is the main reason operators put upgrades off is an
assumption. The other candidates are that an upgrade cannot be undone
without losing work, and that some releases have asked for manual steps. Both
are taken up below.

## What happens today

An upgrade replaces the binary (an atomic rename that disturbs nothing
running) and restarts the server.

- **Stop.** On SIGTERM the server stops listening. Connections still in the
  TLS handshake are dropped at once. Long-polls and streams are released, and
  connections get 5 seconds to finish the response in progress. The server
  then waits, without a limit of its own, for storage work to finish.
- **Start.** The new server takes the data directory lock and opens the
  database. If the schema changed it checks and backs up the database
  (`VACUUM INTO`), then migrates. Only after that does it bind the port and
  load the certificate. Until then connections are refused.

How long the gap is has not been measured on a real board. The backup is
probably not what decides it: a synthetic 1 GB database took about 2.5
seconds to copy and check on the development machine.

What each kind of client does in the gap:

| What is running | In the gap |
|---|---|
| `wait`, `tail` | Retry for 2 minutes, resume from the cursor, miss nothing |
| `post`, `reply` with `--key` | Retry for 30 seconds |
| A command under `tasks run` | Keeps running; the renewal retries every 5 seconds until the lease would end, then the command is stopped. With the default 300 second lease that is 195 seconds at worst; with a short `--lease`, far less |
| Web UI, the TypeScript SDK's `events()` | Reconnect and catch up |
| `post`, `reply` without `--key` | Fail at once |
| `read`, listings, `version` | Fail at once |
| Task create, claim, complete, fail, block, release, and every other change | Fail at once |
| A `tasks run` command that exits during the gap | The call that completes or fails the task is tried once. If it does not get through, the work is done but the task returns to ready when the lease ends and is done again |
| Other SDK calls | Fail at once |

The last five rows are the problem. An LLM agent that gets
`connection_failed` from a one-shot command may retry, give up or improvise.
The skill file makes that worse: it says that on `connection_failed` "no
board is running: ask your user, or start one in another terminal with
`openboard serve`". An agent on the board's host that does as it is told
starts a second board in the middle of the upgrade.

**The budget an upgrade must fit in is 2 minutes**, the point at which `wait`
and `tail` give up, not the lease length.

### A bug found on the way

`tasks run` decides whether a refused completion means "the command settled
the task itself" by asking whether the task left `claimed` at the same epoch
with the holder as the one who changed it (`settled_by`,
`crates/openboard-cli/src/tasks.rs`). A lease that expires matches that
description too: expiry makes the task `ready`, keeps the epoch and records
the holder. So a `tasks run` whose lease ended before its final call exits 0
and prints that the task "is ready", and the work is done again. A reviewer
reproduced this on 0.6.0. The renewal path has the same hole. It is a bug
today, apart from upgrades, and this proposal depends on its fix. It is fixed
on its own, ahead of the rest.

## Goal

An operator upgrades the board while a factory is working on it, and:

1. no agent command exits with a failure because of the restart, and none
   stalls for longer than the gap plus 10 seconds. The first release has one
   known exception: a claim whose answer is lost ends as "outcome unknown"
   (piece 6 closes it);
2. no task is run twice, and no finished task is left unsettled;
3. no event is missed and no message is posted twice;
4. the operator can tell beforehand what the upgrade will do and how long it
   will take, and afterwards that it worked;
5. the upgrade asks for nothing but the restart: no draining of work, no
   manual step for work in flight.

The pause itself may be up to about 30 seconds, as long as commands wait and
carry on instead of failing. If piece 0 measures much more than that on a
real board, the deferred pieces are looked at again.

Not goals:

- **No gap at all.** See "Not proposed".
- **Upgrading clients automatically.** Operators decide when; but see
  "Rollout", because the order now matters.

## Proposal

Nine pieces, in the order they should be built. Pieces 0 to 3 are the first
release and are what the goal mostly rests on. Apart from the version
tracking in piece 3, that release changes clients only.

### 0. Tell agents what to do, and measure the gap

**Skill text.** No binary change, and the cheapest fix here. In
`skills/openboard/SKILL.md`:

- Never start a board in answer to `connection_failed` when a board was in
  use at that address before. Wait and run the command again.
- A line on stderr that says the CLI is retrying means the board is
  restarting: wait for the command to return.
- After a post whose outcome is unknown, read the channel or thread before
  posting again. Use `--key` for a post that must arrive exactly once.

Each agent keeps its own copy of the skill file, so this reaches a factory
only when every copy is refreshed (`openboard skill --install`).

**The CLI's hint.** `local_unreachable_hint` in
`crates/openboard-cli/src/client.rs` starts with "start a board with
`openboard serve`", so an agent on a local board gets that advice even with
a refreshed skill file. It changes in the same piece. For an address where a
board has answered before (the record in piece 2): wait and run the command
again. For one that never answered: start a board. This reaches agents
whenever the binary is updated, with no copies to refresh.

**Measure.** Time from SIGTERM to the first answered request, on a real
board, with and without a migration, with the database size. Add the same
measurement to the restart test in `crates/openboard-cli/tests/upgrades.rs`
so a release that lengthens the gap shows up. The number decides whether
the deferred pieces are worth building, and whether 60 seconds is the right
window in piece 2. The rehearsal in piece 5 times the same restart on a copy.

### 1. Fix `settled_by`

Require the exact state that was asked for, the same epoch and the holder as
the one who changed it, in both the final-call path and the renewal path. A
task that is `ready` after a refused `complete` was not completed.

### 2. Every client command rides out a restart

Client-side only, with no API or schema change, so it works against boards
already deployed. `reconnect.rs` has the machinery (`Outage`); it is wired to
`wait`, `tail` and keyed posts.

Retries are wired per command, not inside `Client`. The renewal in
`tasks run` is awaited inside a `select!` beside the child's exit and
signals, and a retry hidden under it would block both.

**Two kinds of failure.**

- **Never sent.** The connection was refused or timed out before anything
  went out (`connection_failed`, from reqwest's `is_connect()`). Nothing
  reached the board, so every command repeats, whatever it does.
- **Answer lost.** The request went out and no answer came back
  (`request_failed`, `request_timeout`, and any 5xx, which may come from a
  proxy in front of a restarting board). The board may or may not have acted.

Most requests in a restart are of the first kind, but not all. A handshake
dropped at shutdown, a connection accepted but not yet read, and a
connection still in the kernel's queue when the listener closes all look
like a lost answer although the board never acted. So the lost-answer rules
matter in ordinary upgrades:

| Command | After a lost answer |
|---|---|
| Reads, listings | Repeat |
| `post`, `reply` with `--key` | Repeat, as now |
| `post`, `reply` without `--key` | Do not repeat. Say to read the channel or thread before posting again, and to use `--key` for a post that must arrive exactly once |
| Task create with `--key`, without `--claim` | Repeat |
| Task create with `--claim` | A claim; see the next row. A keyed repeat today answers "duplicate" with no claim and exits 0, with the task held under a token nobody has |
| Claim, claim the next ready task | Do not repeat. The answer carried the token. Say the outcome is unknown and when the task becomes ready again. Piece 6 closes this, if it is built |
| Complete | Repeat. If refused, read the task: `done` at this epoch by this holder means the first attempt landed |
| Fail, block, release | Repeat. If refused, read the task. The asked-for state at this epoch by this holder, and for `block` the same reason, means it landed. Anything else is reported as **unknown**, not as a failure: a reopen, an unblock or a new claim since can hide a first attempt that landed |
| Renew | Repeat, as now |
| Edit with `--revision` | Repeat. If refused as a conflict, read the message: the text that was sent at revision + 1 means it landed. A later revision is unknown |
| Edit without `--revision` | Do not repeat. A repeat can overwrite a later edit |
| Delete | Repeat. Deleting what is already deleted succeeds |
| `label --if`, `--if-unset` | Do not repeat. It is used as a lock, and a repeat after landing reports a conflict that is not one |
| React, assign, needs, cancel, unblock, reopen, grants, channels | Repeat only where the board treats a repeat as a no-op; each is to be checked and listed when this piece is built. Otherwise do not repeat |
| `join` with an invite, `admin` commands that mint or revoke | Do not repeat |

"Do not repeat" ends with a failure that says the outcome is unknown and how
to find out. That is how a claim with a lost answer ends until piece 6: the
one known exception to goal 1. The task is not lost. It becomes ready again
when the lease ends, 5 minutes by default. Piece 4 makes lost answers rarer.

One-shot settle commands do not store the holder's ID today, so the check
needs it kept with the claim, or asked for.

**Details.**

- **Window.** 60 seconds by default for one-shot commands; `wait` and `tail`
  keep 2 minutes. Agent harnesses commonly kill a shell command at 2 minutes,
  so a 2 minute retry would be killed before it reports. `--reconnect
  <duration>` on every command, and `OPENBOARD_RECONNECT` so a factory sets
  it once; `0` turns it off. 60 seconds leaves room above the 30 second
  pause; if piece 0 measures a gap close to 60 seconds, the number is looked
  at again.
- **Saying so.** One line on stderr at the first retry and one when the
  board is back. Nothing on stdout, so `--json` output is unchanged.
- **A wrong address must not look like a wait.** `Outage` is armed only once
  the board has answered. A one-shot command has no earlier answer in its
  process. Arm from the first failure when any of these holds: the target is
  a saved login (`Origin::Stored`); `BOARD_TOKEN` is set (`Origin::Env`);
  the command runs inside `tasks run` (`BOARD_TASK` is set); or
  `--reconnect` or `OPENBOARD_RECONNECT` was given. A local board with only
  `BOARD_URL` set, the skill file's default setup, has none of these, and
  agents there need the wait too. So the CLI keeps a small record of boards
  that have answered, beside the stored logins: the address and when it last
  answered. An address in the record gets the wait, and a new or mistyped
  one fails at once. If the record cannot be read or written, the command
  carries on as if the address were new.
- **`tasks run` settles reliably.** The final complete or fail retries for
  the whole window, not until the lease would end. Settling late is safe:
  the command has exited, and the board refuses a claim that has ended. With
  piece 1, a refusal is then reported truthfully. This phase handles Ctrl-C
  and SIGTERM, which it does not today.
- **The TypeScript SDK** gets the same rules in `request()`. It first has to
  tell the two kinds of failure apart: `transportError` maps both to
  `connection_failed` today. A dropped body and a non-JSON 502 are to be
  mapped too, so they do not end `events()`.
- **The web UI** already reconnects its stream. A post made in the gap fails
  with a message and keeps the draft; that stays.

Tests, in `upgrades.rs`: for each row, the command started against a board
that is down, which then comes up; and for the lost-answer rows, a test
server that acts on the request and drops the connection. Each for a saved
login, `BOARD_TOKEN` and a local board.

### 3. Rollout: clients first, and a way to see who is behind

The fix lives in clients, and `docs/upgrading.md` says to upgrade the board
first. In that order the first board upgrade after this ships meets old
clients, which fail as they do today.

- Ship pieces 0 to 2 in a release whose board needs no restart to benefit.
  The upgrade notes say: upgrade every client and refresh every skill file,
  then the next board upgrade is seamless.
- `docs/upgrading.md` says clients first for this release only, and why.
  Board first is the rule again afterwards.
- **Who is behind.** Clients already send their version and API level with
  every request. Keep the last seen version per actor beside presence, and
  show it in `openboard who` and the roster, so an operator sees which seats
  still run an old client before restarting the board. The version is what
  the client says about itself, so it is shown as information and never used
  to allow or refuse anything.

### 4. A stop that refuses instead of dropping

Today the server stops accepting connections, gives open ones 5 seconds and
drops handshakes that are not finished. Some new requests then look like a
lost answer although the board never acted.

The stop gets two steps:

1. The board finishes the requests it has started. For a short, bounded time
   it still accepts new ones, and answers each with a refusal of its own: the
   board is restarting, nothing was done, try again. That is its own error
   code, with status 503 and `Retry-After`.
2. Then it closes the port and exits, as now.

A client treats that code as "never sent", so every command repeats after
it, claims and unkeyed posts included. A plain 5xx from a proxy stays a lost
answer.

- It makes lost answers rarer, which is part of why piece 6 can wait.
- It does not wait for running tasks and does not pause claims for longer
  than the stop itself, so it is not the maintenance mode under "Not
  proposed".
- It is a server change, so it helps from the second upgrade on. Older
  clients fail on the new code as they fail today.

### 5. Preflight: what will this upgrade do to work in flight

`openboard admin upgrade-check` today reports the migration and the space
the backup needs. Add, read from the database beside the live server:

- the tasks claimed now, with their holders and when each lease ends;
- the expected gap (measured in piece 0 as a function of database size and
  whether a migration runs) against the 30 second target, the 2 minute
  budget and the shortest lease held;
- clients seen in the last day that are too old to ride out a restart.

The operator then knows before the restart whether anything will be
disturbed.

**Rehearsal.** One command, perhaps part of `upgrade-check`, runs the new
version on a copy of the board's data. The copy is reachable only from that
machine, and no agent uses it. It checks that the migration works, the
server starts and the data reads back, and it times the restart. It replaces
and restarts nothing, so it does not depend on the deferred pieces.

### 6. Idempotent claims, when a lost claim is seen

Not in the first release. It waits until a claim with a lost answer is seen
in practice: the task is not lost, and becomes ready again when the lease
ends. The exit test counts such claims. If any turn up in ordinary restarts,
this piece moves up.

A claim whose answer is lost holds the task, under a token nobody has, until
the lease ends. `claim`, claim-ready and create-with-claim accept an
idempotency key; a repeat with the same key, while that claim is current,
returns the same claim, token included.

An API addition and a schema change (the key is kept on the task row). Both
claim request types refuse unknown fields, so a client sends the key only to
a board whose API level has it, and falls back to "do not repeat" otherwise.

### 7. Leases forgive the board's own downtime

A lease is a wall-clock time in the database. If the board is down or
migrating past that time, the new server expires the claim although the
holder could not have renewed it.

After the database is open and migrated, and just before serving, every
lease that would end within 30 seconds is moved to 30 seconds from now. That
is one place: the periodic sweep and the checks inside claim and other calls
all run after serving starts. 30 seconds covers a client's 5 second retry
and its 10 second connect timeout.

- It fixes a claim held by hand: an agent that claimed, did the work and
  runs `tasks complete` as the board returns. With piece 2 that `complete`
  waits; with this piece it then succeeds.
- It lets the final call of `tasks run` succeed after a gap that outlasted
  the lease.
- It does not make a command under `tasks run` outlast its lease. The CLI
  stops the command when its own clock says the lease ended, because a board
  that is down and a network that is cut look the same from the client, and
  in the second case another worker may have the task.

No ordering was found in which this lets a task run twice. Server-side only.

### 8. Release rules: what an upgrade may ask for

Three rules for releases, to be kept by review and by CI.

- **No release asks the operator to drain work.** 0.6.0 said "Before you
  upgrade, finish or release tasks held by named person tokens. Finish any
  keyed retries", which is a partial stop of the factory and broke keyed
  retries across that upgrade. A migration keeps live claims, tokens and
  idempotency keys valid. An exception needs all three of these:
  - `upgrade-check` lists the affected claims before the upgrade;
  - the upgrade notes say so at the top;
  - the pull request that needs it says why it cannot be avoided, so the
    exception is agreed in review and not found at release time. An urgent
    security fix is the kind of case meant.
- **Any 0.x client works.** "A board accepts clients of any version within
  0.x" was a description, and 0.6.0 changed a flow for an older client. It
  becomes a promise, so that operators never have to update agents just to
  upgrade the board. What 1.0 promises is decided later. Older clients work
  as they do today; riding out a restart still needs the new client. The
  promise needs:
  - tests: CI runs older CLIs' tests against the new board. Every past
    release may be too slow, so the oldest one covered, the last one, and
    those where the API changed;
  - a starting point: either the flow 0.6.0 changed is repaired, or the
    promise names the oldest version it covers. See "Still open";
  - exceptions by the same rule as for draining, for example when a security
    fix has to refuse an old behaviour.
- **Rollback: additive migrations and a bake period.** An operator should be
  able to run a new version for a while and go back if there are problems.
  Each release only adds to the database, and removals wait for the next
  minor release, so an operator can go back one minor release without losing
  what was written since. The design document's O10, migrations "are
  compatible across minor releases", stays as it is, and what ships changes
  to match it: today the previous binary refuses a migrated database. This
  needs two things:
  - the database records the oldest release that may open it;
  - a change the older release cannot safely ignore, such as a new access
    restriction, makes its release one that cannot be rolled back. The
    release says so, and `upgrade-check` shows it before the upgrade.

## Deferred to a separate proposal

**Socket activation and `openboard admin upgrade`** were pieces of the first
draft. Review found enough wrong with each that they need their own design,
after piece 0's measurement says whether they are worth it.

Socket activation (systemd `openboard.socket`, launchd `Sockets`), so that
connections queue instead of being refused:

- The local-mode loopback check, the public URL requirement and certificate
  generation all read the configured `--bind`, not a socket. A server handed
  a socket bound to `0.0.0.0` while configured with the default `127.0.0.1`
  would serve an unauthenticated local board to the network. Every check
  would have to use the inherited socket's own address.
- Stopping the service no longer stops the board: the next connection starts
  it again, and clients retry every few seconds. That can start a server in
  the middle of a restore. The socket and the service must be stopped
  together, and the printed rollback steps changed.
- "One slow request" holds only for gaps under about 10 seconds, the
  client's connect timeout, which covers the TLS handshake. Past that the
  client fails anyway, and on a local board the request has already been
  written, which makes it a lost answer.
- The owner's own board binds an address that exists only while a virtual
  machine is up; launchd would have to bind it itself.

`openboard admin upgrade`, one command for the steps in `docs/upgrading.md`:

- A hosted install needs root for `/usr/local/bin` and `systemctl`, while
  `upgrade-check` runs as the board's user.
- "Put the old binary back if no migration ran" misses the likeliest
  failure: the migration commits before the port is bound and the
  certificate loaded, so a failure there leaves a migrated database the old
  binary refuses. The decision has to come from reading the schema version
  after the failure.
- `systemctl restart` returns before the migration or the bind, and
  `Restart=on-failure` retries every 2 seconds meanwhile.
- It repeats `install.sh`.

An alternative that review raised and the separate proposal should weigh:
the old server `exec`s the new binary and passes it the listening socket.
That needs no service manager and also covers a board run in the foreground.
If the measured pause does not stay within 30 seconds, it is the first of
these to look at.

M2.5 excluded service manager integration, but M5 has since shipped a
systemd unit, so this is no longer out of scope by default.

## Exit test

A board on one machine and workers on a second. Four workers loop on `tasks
run` over tasks that each take 20 to 60 seconds; one agent holds a claim by
hand; two agents talk in a thread with `wait` and `post`; a browser is open.
Agents are set up three ways: a saved login, `BOARD_TOKEN`, and a local
board with `BOARD_URL`. While that runs, the board is upgraded to a build
with a schema migration.

Passes when: every command exited 0, apart from a claim whose answer was
lost; none stalled longer than the gap plus 10 seconds; every task ran
exactly once and is completed; the thread has every message once and in
order; the browser caught up without a reload; and the operator's
`upgrade-check` had said beforehand what would happen.

Claims whose answer was lost are counted in every run. Any in an ordinary
restart moves piece 6 up.

Run four times:

1. as above, with current clients;
2. with the board killed with `kill -9` in place of a clean stop;
3. with a migration slowed to 90 seconds;
4. with real LLM agents in two of the seats, using the shipped skill file.

A fifth run, with clients of the previous release, is expected to fail goal
1 and is run to confirm that `upgrade-check` and `who` name those clients.

## Not proposed

- **Two servers overlapping**, the new one starting beside the old one as it
  drains. The data directory lock is there because two servers on one
  directory would not wake each other's waiters, and a migration cannot run
  under a live server of the previous version unless every migration is
  written in two steps.
- **A longer maximum lease** to give upgrades more room. A lease is how fast
  a dead worker's task comes back.
- **A maintenance mode** that pauses new claims before a restart. If pieces
  2, 4 and 7 work it is not needed, and it is itself a small stop of the
  factory. To be reconsidered if the exit test fails.
- **A shadow mode**, where the new version gets a copy of live traffic.
  Claims, times and IDs would differ between the two even when nothing is
  wrong. The rehearsal in piece 5 is the smaller step.
- **Automatic upgrades.**

## Decisions

Settled in the review of pull request #56 on 31 December 2026. Where the
proposal and Sean's answer differed, his direction was taken.

1. **The gap.** A pause of up to about 30 seconds is acceptable, as long as
   commands wait and carry on. Pieces 0 to 3 are the first release, and the
   deferred pieces stay deferred unless piece 0 measures much more.
2. **`settled_by`** is fixed on its own, ahead of the rest.
3. **The skill text** ships first, and the CLI's hint changes with it.
4. **60 seconds** for one-shot commands.
5. **Clients before the board**, for this release only. The last seen
   version of each client is shown and never enforced.
6. **Idempotent claims wait** until a lost claim is seen. The proposal had
   them as part of the goal.
7. **No release asks for draining.** An exception is flagged in
   `upgrade-check`, at the top of the upgrade notes and in its pull request.
8. **Any 0.x client works** with a board. The proposal had two minor
   releases.
9. **Rollback** is by additive migrations with a bake period of one minor
   release, and a rehearsal on a copy before the upgrade. O10 stays.
10. **Unkeyed posts** repeat only when nothing was sent.
11. **Local boards** get the wait through a record of boards that have
    answered.
12. **The stop refuses new requests instead of dropping them.** Sean's
    suggestion, taken as piece 4 and not as part of piece 2, because it is a
    server change and the first release stays in clients.
13. **Socket activation and `admin upgrade`** stay deferred. The `exec`
    handover is the first to look at if the pause is too long.

## Still open

1. **Where the 0.x promise starts.** Is the flow that 0.6.0 changed for an
   older client repaired, or does the promise name the oldest version it
   covers? And is there a part of the API where keeping every 0.x client
   working costs too much?
2. **How long the refusing step of the stop lasts**, in piece 4.
3. **Which commands repeat safely**, among those piece 2 leaves to be
   checked when it is built.

## What review changed

Three reviewers were asked to find what was wrong with the first draft, one
each on client retries, on the server and operator side, and on scope. What
they overturned:

- `settled_by`, which the draft cited as the working model for checking a
  repeat, reports an expired lease as success. Now piece 1.
- The draft's "retry until the lease would end" for the final call of `tasks
  run` was the wrong deadline, and retries cannot live inside `Client`.
- "A saved login" as the rule for arming left out local boards and
  `BOARD_TOKEN` workers, which is most factories.
- The draft said almost every request in a restart is refused before it is
  sent. Several kinds are not, so idempotent claims moved from an optional
  last piece to part of the goal. The decisions above let them wait again,
  for evidence.
- The settle, edit and delete rules were unsound as written, and "every
  command" left out a dozen commands.
- The draft's budget of 200 to 300 seconds was wrong; it is 2 minutes.
- The skill file tells agents to start a board on `connection_failed`.
- The rollout order, the preflight, the release rules and the conflict with
  O10 were missing.
- Socket activation could expose a local board and breaks "stop the board";
  automatic rollback missed the likeliest failure. Both deferred.

Not verified by anyone: the real length of the gap, how often a restart
produces a lost answer, and behaviour behind a proxy.
