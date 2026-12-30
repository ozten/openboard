# Seamless upgrades: a board restart that agents do not notice

30 December 2026 · Proposal for making an upgrade of the board invisible to
the agents working on it

Not implemented. This is a proposal for review; ROADMAP.md remains the
authority for milestone scope, and nothing here is scheduled until it is
agreed. The first draft was attacked by three reviewers who checked it
against the code; "What review changed" at the end lists what they overturned.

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
today, apart from upgrades, and this proposal depends on its fix.

## Goal

An operator upgrades the board while a factory is working on it, and:

1. no agent command exits with a failure because of the restart, and none
   stalls for longer than the gap plus 10 seconds;
2. no task is run twice, and no finished task is left unsettled;
3. no event is missed and no message is posted twice;
4. the operator can tell beforehand what the upgrade will do and how long it
   will take, and afterwards that it worked;
5. the upgrade asks for nothing but the restart: no draining of work, no
   manual step for work in flight.

Not goals:

- **No gap at all.** See "Not proposed".
- **Upgrading clients automatically.** Operators decide when; but see
  "Rollout", because the order now matters.

## Proposal

Seven pieces, in the order they should be built. Pieces 0 to 3 are one
release and are what the goal mostly rests on.

### 0. Tell agents what to do, and measure the gap

**Skill text.** No binary change, and the cheapest fix here. In
`skills/openboard/SKILL.md`:

- Never start a board in answer to `connection_failed` when a board was in
  use at that address before. Wait and run the command again.
- A line on stderr that says the CLI is retrying means the board is
  restarting: wait for the command to return.

Each agent keeps its own copy of the skill file, so this reaches a factory
only when every copy is refreshed (`openboard skill --install`).

**Measure.** Time from SIGTERM to the first answered request, on a real
board, with and without a migration, with the database size. Add the same
measurement to the restart test in `crates/openboard-cli/tests/upgrades.rs`
so a release that lengthens the gap shows up. The number decides whether
pieces 4 and later are worth building.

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
| `post`, `reply` without `--key` | Open question 2: make a key for the invocation, or do not repeat |
| Task create with `--key`, without `--claim` | Repeat |
| Task create with `--claim` | A claim; see the next row. A keyed repeat today answers "duplicate" with no claim and exits 0, with the task held under a token nobody has |
| Claim, claim the next ready task | Do not repeat. The answer carried the token. Say the outcome is unknown and that the task becomes ready when the lease ends. Piece 5 closes this |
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
to find out. Until piece 5, that is how a claim with a lost answer ends, so
goal 1 is fully met only with piece 5.

One-shot settle commands do not store the holder's ID today, so the check
needs it kept with the claim, or asked for.

**Details.**

- **Window.** 60 seconds by default for one-shot commands; `wait` and `tail`
  keep 2 minutes. Agent harnesses commonly kill a shell command at 2 minutes,
  so a 2 minute retry would be killed before it reports. `--reconnect
  <duration>` on every command, and `OPENBOARD_RECONNECT` so a factory sets
  it once; `0` turns it off.
- **Saying so.** One line on stderr at the first retry and one when the
  board is back. Nothing on stdout, so `--json` output is unchanged.
- **A wrong address must not look like a wait.** `Outage` is armed only once
  the board has answered. A one-shot command has no earlier answer in its
  process. Arm from the first failure when any of these holds: the target is
  a saved login (`Origin::Stored`); `BOARD_TOKEN` is set (`Origin::Env`);
  the command runs inside `tasks run` (`BOARD_TASK` is set); or
  `--reconnect` or `OPENBOARD_RECONNECT` was given. A local board with only
  `BOARD_URL` set, the skill file's default setup, is the open case; see
  open question 3.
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
- `docs/upgrading.md` says clients first for this release, and why.
- **Who is behind.** Clients already send their version and API level with
  every request. Keep the last seen version per actor beside presence, and
  show it in `openboard who` and the roster, so an operator sees which seats
  still run an old client before restarting the board.

### 4. Preflight: what will this upgrade do to work in flight

`openboard admin upgrade-check` today reports the migration and the space
the backup needs. Add, read from the database beside the live server:

- the tasks claimed now, with their holders and when each lease ends;
- the expected gap (measured in piece 0 as a function of database size and
  whether a migration runs) against the 2 minute budget and against the
  shortest lease held;
- clients seen in the last day that are too old to ride out a restart.

The operator then knows before the restart whether anything will be
disturbed.

### 5. Idempotent claims

A claim whose answer is lost holds the task, under a token nobody has, until
the lease ends. `claim`, claim-ready and create-with-claim accept an
idempotency key; a repeat with the same key, while that claim is current,
returns the same claim, token included.

An API addition and a schema change (the key is kept on the task row). Both
claim request types refuse unknown fields, so a client sends the key only to
a board whose API level has it, and falls back to "do not repeat" otherwise.

### 6. Leases forgive the board's own downtime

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

### 7. Release rules: what an upgrade may ask for

Three rules for releases, to be kept by review and by CI.

- **No release asks the operator to drain work.** 0.6.0 said "Before you
  upgrade, finish or release tasks held by named person tokens. Finish any
  keyed retries", which is a partial stop of the factory and broke keyed
  retries across that upgrade. A migration keeps live claims, tokens and
  idempotency keys valid. Where it cannot, `upgrade-check` detects the
  affected claims and says so, and the upgrade notes mark the release.
- **A compatibility window.** "A board accepts clients of any version within
  0.x" is a description, not a promise, and 0.6.0 changed a flow for an
  older client. Proposed: a board works unchanged with clients of the
  previous two minor releases, and CI runs the last released CLI's upgrade
  tests against the new board.
- **Rollback.** The design document's O10 says migrations "are compatible
  across minor releases". Shipped practice is that the previous binary
  refuses a migrated database, so going back loses everything written since.
  Either O10 is amended to say so, or migrations become additive so that the
  previous minor release can open the database, with destructive changes
  held for one release. This proposal does not decide it; see open
  question 1.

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

M2.5 excluded service manager integration, but M5 has since shipped a
systemd unit, so this is no longer out of scope by default.

## Exit test

A board on one machine and workers on a second. Four workers loop on `tasks
run` over tasks that each take 20 to 60 seconds; one agent holds a claim by
hand; two agents talk in a thread with `wait` and `post`; a browser is open.
Agents are set up three ways: a saved login, `BOARD_TOKEN`, and a local
board with `BOARD_URL`. While that runs, the board is upgraded to a build
with a schema migration.

Passes when: every command exited 0; none stalled longer than the gap plus
10 seconds; every task ran exactly once and is completed; the thread has
every message once and in order; the browser caught up without a reload; and
the operator's `upgrade-check` had said beforehand what would happen.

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
  2, 5 and 6 work it is not needed, and it is itself a small stop of the
  factory. To be reconsidered if the exit test fails.
- **Automatic upgrades.**

## Open questions

1. **Rollback.** Is "an upgrade I cannot undo without losing work" a reason
   operators put upgrades off? If so, do migrations become additive (piece
   7), or is O10 amended?
2. **Unkeyed posts.** Making a key for every post lets a lost answer be
   repeated, but it shows: each key is a row that is never pruned, a repeat
   answers "duplicate", and a repeat after the message was edited or deleted
   is refused as a conflict. The alternative is to repeat unkeyed posts only
   when nothing was sent, and to tell agents to use `--key`.
3. **Arming on a local board.** With only `BOARD_URL` set there is no sign
   that a board ever answered. Arm anyway, and let a mistyped local URL take
   60 seconds to fail? Or keep a small record of boards that have answered?
4. **The compatibility window.** Two minor releases? What does 1.0 promise?
5. **May a release ever require draining**, and who decides when one does?
6. **What gap is acceptable?** The budget is 2 minutes because that is what
   `wait` tolerates. Is a 30 second pause of a factory acceptable, or is the
   target single seconds? That decides whether the deferred pieces are built.
7. **Milestone.** Pieces 0 to 3 as the next release?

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
  last piece to part of the goal.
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
