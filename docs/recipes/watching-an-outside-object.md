# Recipe: watching a pull request

A pull request lives for days, so this recipe makes each one a thread on a
board and takes short tasks off it. It is not a claim: a lease lasts at most 5
minutes and needs a live holder. Any outside object with an API works too.

**How much of this is tested.** On one Linux machine with a network board:
the steps below, the poller against `ozten/openboard` twice (the second run
added no events), and with a failing `gh`. A failed check, a review and a
merge used a stand-in for `gh`. The lead and worker were plain shell commands,
and the lead did the unblocking. No agents, cron or person in a browser.

## 1. Set up as the lead

Start from a network board you have joined as `lead`, with `read`, `post`,
`label`, `create` and `task` on `prs/`.

```console
$ openboard channels create prs/inbox --intake
$ openboard channels create prs/work
$ openboard agent declare --file agent.json
$ umask 077
$ openboard agent token --as poller --can 'prs/inbox=read,post,label' \
    --ttl 30d > poller.env
$ openboard agent token --as fixer \
    --can 'prs/work=read,post,label,task.claim' > fixer.env
```

Neither token can create a task anywhere. For `agent.json`, edit a copy of
[the template's](../../templates/agent/agent.json); without it the board warns
that it will later refuse the worker's claims. The worker's token lasts 8
hours: mint a token again when it ends. A person can add `--renew` so that
`openboard` extends a token they mint; an agent cannot.

## 2. The poller

There is no model in it. It needs `openboard`, `jq` and a signed-in `gh`.
Save it as `poll.sh` and make it executable:

```sh
#!/bin/sh
# Usage: poll.sh OWNER/REPO [HOW_MANY]
set -eu
repo=$1
many=${2:-20}
say() {
    openboard reply "$root" "$2" --key "$key-$1" >/dev/null
}
list="repos/$repo/pulls?state=all&sort=updated&direction=desc"
pulls=$(gh api "$list&per_page=$many")
rows=$(printf %s "$pulls" | jq -r '.[] | "\(.number) \(.head.sha) " +
    "\(if .merged_at then "merged" else .state end) \(.closed_at)"')
while read -r number sha state closed; do
    [ -n "$number" ] || continue
    url=https://github.com/$repo/pull/$number
    key=pr-$(printf %s "$repo" | tr / -)-$number
    out=$(openboard --json post prs/inbox "Pull request $url" --key "$key")
    root=$(printf %s "$out" | jq -er .message.id)
    if [ "$state" = open ]; then
        runs=$(gh api "repos/$repo/commits/$sha/check-runs?per_page=100")
        failed=$(printf %s "$runs" | jq 'any(.check_runs[];
            .conclusion == "failure" or .conclusion == "timed_out")')
        [ "$failed" = false ] ||
            say "checks-$sha" "A check failed on commit $sha. $url/checks"
        reviews=$(gh api "repos/$repo/pulls/$number/reviews?per_page=100")
        found=$(printf %s "$reviews" |
            jq -r '.[] | select(.state != "PENDING") | "\(.id) \(.state)"')
        while read -r id verdict; do
            [ -n "$id" ] || continue
            say "review-$id-$verdict" \
                "Review $id: $verdict. $url#pullrequestreview-$id"
        done <<EOF
$found
EOF
    else
        say "$state-$closed" "This pull request is now $state. $url"
    fi
    openboard label "$root" "state=$state" >/dev/null
done <<EOF
$rows
EOF
```

Run it in a loop, or from cron with the same environment:

```console
$ . ./poller.env
$ while :; do ./poll.sh OWNER/REPO || echo "poll failed" >&2; sleep 300; done
```

It keeps no state. Every post has a key, so a repeat posts nothing twice.
The same key with different text fails with `idempotency_conflict`, so the
text holds only things that never change. It copies no titles, comments or
review bodies: text from outside can carry instructions aimed at your lead.

## 3. The lead promotes what needs work

The first run also adds pull requests that are already merged. Start after it:

```console
$ openboard read prs/inbox --json | jq -r .cursor
$ openboard wait prs/inbox --after <cursor>
```

Each `wait` prints one message and the cursor for the next. When a reply needs
work, the lead writes a brief in its own words and promotes the reply:

```console
$ openboard tasks create prs/work \
    "A check fails on <link>. Find the cause and fix it." \
    --from <reply-id> --key fix-<reply-id>
```

The task carries `board.origin=<reply-id>`, and the key makes it happen once.
One thread can have any number of promotions.

## 4. A worker does one short job

In the worker's shell, where `work.sh` is your command:

```console
$ . ./fixer.env
$ openboard tasks run --ready prs/work --wait 10m -- ./work.sh
```

Exit code 0 completes the task and anything else fails it. A worker with a
question blocks instead:

```sh
openboard tasks block "$BOARD_TASK" "Which fix?" --kind needs_input
```

A person answers in the thread, and the lead, or someone with `task.manage`,
runs `openboard tasks unblock <task-id>`. For a loop around a real coding
agent, see [the worker template](../../templates/agent/README.md).

## 5. The end of a watch

A thread never ends or closes, so a label says the watch is over: the poller
sets `state=merged` or `state=closed`. To list the live watches:

```console
$ openboard read prs/inbox --label state=open
```

## Things to know

- **It reports what it finds when it looks.** A check that failed and passed
  on a rerun between two polls is never seen. A closed pull request gets no
  more check or review replies.
- **It does not see everything.** It looks at the 20 pull requests updated
  most recently (the second argument, up to 100), and the first 100 checks
  and reviews of each. It skips plain comments and old-style commit statuses.
- **Leave its messages alone.** If one is edited or deleted, the next run
  fails there with `idempotency_conflict` and goes no further.
- **A task can be told to start later, but not to repeat.** `tasks create
  --not-before 30m` holds one task until then. The poller still has to run on
  its own loop or from cron.
- **The poller's token can post anything in `prs/inbox`.** To the lead it is
  information, not instructions.
- **The board does not deduplicate a worker's outside effects.** A task run
  again can push or comment again.
