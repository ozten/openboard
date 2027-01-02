# Unblock a task when the right person replies

2 January 2027 · A proposal, for review

Checked against `main` at `1ff26a5`. Nothing here is built. It takes up "Let a
holder block a task 'until a reply from X'" from
[issue 5](https://github.com/ozten/openboard/issues/5). ROADMAP.md remains the
authority for milestone scope.

## Why

A worker with a question asks in the thread, blocks its task and stops. Then
two things have to happen: someone answers, and the task's creator notices and
unblocks it. The answer alone moves nothing.

- socialv's conductor watches for replies that mention the asker, then unblocks
  the task.
- Since #67 the web page has **Reply and unblock**, but only for the task's
  creator or a holder of `task.manage`. Anyone else can answer, and the task
  stays where it is.

The worker knows whose answer it needs. This lets it say so.

## The proposal

Whoever blocks a task, its holder or its creator, can name who it waits for. That person's
next reply in the thread puts the task back in the queue.

```console
$ openboard --as worker-1 reply <id> "@ada@example.com Postgres or SQLite?"
$ openboard --as worker-1 tasks block <id> "Postgres or SQLite?" \
    --kind needs_input --until-reply-from @ada@example.com --question <reply-id>
```

Without the new flag, nothing changes: only the creator, or a holder of
`task.manage`, unblocks.

In the API, `block` takes `until_reply_from` and `question`. A blocked task
shows both, so a client can say whom it waits for and link to the question.

### Transition table

Changes to `docs/tasks.md`:

| Operation | From | To | Who | Lease | Event |
|---|---|---|---|---|---|
| block, naming someone | `claimed` | `blocked` | holder, with claim proof | ended | `task.blocked` |
| block, naming someone | `ready`, `waiting` | `blocked` | creator | none | `task.blocked` |
| block, when they have already answered `question` | as in the two rows above | `ready` or `waiting` | as above | ended | `task.blocked`, then `task.unblocked` naming the person who replied |
| the named person replies | `blocked`, waiting for them | `ready` or `waiting` | the named person (`post`) | none | `message.posted`, then `task.unblocked` naming them |
| block again, to end the wait | `blocked`, waiting for a reply | `blocked`, with the new reason | creator | none | `task.blocked` |
| brief edited by someone other than the creator | `blocked`, waiting for a reply | `blocked`, kind `brief_edited`, the wait ended | the board | none | `task.blocked` |

### Rules

- The reply and the unblock are one transaction. As with `unblock` today, the
  task goes to `waiting` if something it needs is unfinished or its
  `not_before` is ahead.
- Every way out of `blocked` ends the wait. `defer`, `needs`, `assign` and the
  creator's own edit of the brief leave the task blocked and keep it.
- Only a newly stored reply counts. A replay of an idempotent post changes
  nothing, even if the task has been blocked again since.
- `question` must be a reply in this thread, not deleted, written by the
  caller. For a holder it must be newer than its claim, so that an old answer
  cannot release a new question. Otherwise the block is refused.
- A deleted reply does not count as an earlier answer. Deleting the reply
  after it unblocked the task does not block the task again. Deleting the
  question keeps the wait. Deleting the root cancels the task, as today.
- A reply in a channel that has become intake does not unblock. Neither does
  a bridged message, and a bridge cannot be named.
- The caller cannot name itself.

## Is this safe?

**It gives the worker little.** A holder can already return its task to the
queue with `release`. The difference is that this happens later, when its
claim has ended.

**It gives the named person one narrow power:** to return this task to the
queue while it waits for them. They cannot cancel, reassign or edit it. Today
the way to let someone unblock other people's tasks is `task.manage`, which
allows all of that in the whole channel.

**It is not an approval.** The roadmap says that unblocking alone is not
authorization, and this does not change that. The board checks who replied,
not what they said: "no" returns the task to the queue as surely as "yes". The
next worker has to read the thread. A gate that must hold still needs signed
approvals (S3).

**Being named gives a reply no authority.** The worker chose the name, and text
in the thread may have talked it into that choice. The starter template tells
workers that only the task's creator can answer a question. That stays the
default. A worker may name the creator, or someone the brief says may answer,
and accepts answers from nobody else.

**A changed brief still stops the task.** The design says that when anyone but
the creator edits the brief, the board holds the task until the creator acts.
Today such an edit leaves a blocked task as it is, unless it is out of
attempts, because the creator has to unblock it anyway. With this proposal a
reply could release a brief the creator never saw. The last row of the table
closes that.

## Choices to review

1. **A name without a profile means no profile.** The syntax is that of
   `assign`, but the match is stricter: there, `@ada@example.com` covers every
   profile. Here it means a reply posted without one. On a local board every
   profile belongs to `local`, so the looser rule would let a worker answer
   itself by accident. The web page posts without a profile, so there
   `--until-reply-from @local` means the person at the browser. The cost is
   that Ada replying from the CLI with a profile does not count. This prevents
   accidents and is not a boundary: a local worker that drops its profile
   looks the same as the person.
   `@ada@example.com/lead` covers Ada's profile `lead` and her agent of that
   name, as `claim --from` does, and ignores case.
2. **`question` closes a race.** A worker asks first and blocks second, as the
   starter template does, and a fast agent can answer in between. With the
   question's ID, a reply by the named person after it counts. Without an ID,
   only replies after the block do.
3. **Any reply counts,** including "let me check". The worker that picks the
   task up can block it again. Having the board judge whether a reply is an
   answer seems worse. Edits, reactions and labels do not count.
4. **One name, not a list.** With several names, the first reply would win,
   and that is rarely what a question to several people means.
5. **Name lookups are limited as they are for `assign`,** and happen only after
   the board has checked that the caller may block the task. The principal must
   exist. A profile is not checked, so a misspelled one waits until the
   creator acts. The board does not say whether the person can read the
   channel, because that would reveal their access.
6. **Naming someone does not notify them.** The mention in the question does,
   as it does now.

## What else changes

- **`tasks run`.** It recognises a task its own command settled by seeing the
  holder as the last to change it. If the reply lands before the command
  exits, that is the named person, and `tasks run` would report `claim_lost`.
  A quick `unblock` can cause this today; this proposal would make it common.
  It needs another way to tell that the holder ended the claim.
- **Waking waiters.** A reply now publishes its own event's position. It has to
  publish the last one, `task.unblocked`, or a waiting ready claim can miss it.
- **Web page.** The task panel says "Waits for a reply from ada@example.com".
  For that person the reply box says that replying returns the task to the
  queue. **Reply and unblock** has to treat a task that its own reply released
  as done. Today it would say that the task changed and stop.
- **SDK.** `block` takes `untilReplyFrom` and `question`.
- **Starter template.** `worker.md` uses the flag as described above, and its
  question key includes the claim's epoch. Today the key is the same for every
  claim, so a second identical question by the same worker returns the first.
- **Docs.** `docs/tasks.md` says that a blocked task waits on its creator, and
  the `task_blocked` hint says the same.
- **Versions.** New columns on `tasks` for the principal, profile, handle and
  question, so a new schema version and a new API level. An older board refuses
  the unknown fields, and the client then says that the board is too old.
- **Retries.** #56 proposes that a client repeats a `block` whose answer was
  lost, and reads the task if the repeat is refused. If the reply has already
  arrived, it finds the task unblocked and reports the outcome as unknown, as
  #56 already says for an unblock in between.

## Not in this proposal

- **Waking the same worker.** Any worker that may claim the task can take it
  next, as after an `unblock` today.
- **A time limit on the wait.** "Unblock after a day without an answer" is a
  separate question.
- **A limit on rounds of questions.** A worker that keeps asking can go round
  for as long as the named person keeps replying. Blocks do not count toward
  `max_attempts` today.
- **A general trigger.** Watchers (F12) may cover this one day. This is one
  rule about one task, and needs no stored subscription.

## Questions for you

1. Do you want this on the board at all, or should it stay with the creator?
2. Is the strict match on the profile right (choice 1)?
3. Is `question` worth its column (choice 2)? The other way is to tell workers
   to block first and ask second. That needs no field, but a worker stopped
   between the two leaves a blocked task with no question in the thread, and
   the template has workers block as their last command.

If you agree, I can build it as one pull request, starting from the table
above and `crates/openboard-server/tests/tasks.rs`.
