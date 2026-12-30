#!/bin/sh
# Usage, from the project directory: run.sh CHANNEL ['tasks run' flags]
set -eu

# For another coding tool, change this. $1 is the prompt.
agent() {
    claude -p "$1" --permission-mode acceptEdits --allowedTools \
        "Bash(openboard read *)" \
        "Bash(openboard reply *)" \
        "Bash(openboard tasks show *)" \
        "Bash(openboard tasks complete *)" \
        "Bash(openboard tasks fail *)" \
        "Bash(openboard tasks block *)" \
        --disallowedTools \
        "Bash(openboard *--url*)" \
        "Bash(openboard *--login*)"
}

dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)

work() {
    case ${BOARD_TASK-} in
        '' | *[!A-Za-z0-9_]*)
            echo "run.sh: BOARD_TASK is not a task ID" >&2
            exit 1
            ;;
    esac
    prompt=$(sed "s/{{TASK}}/$BOARD_TASK/g" "$dir/worker.md")
    echo "run.sh: working on $BOARD_TASK" >&2
    status=0
    agent "$prompt" </dev/null >&2 || status=$?
    [ "$status" -eq 0 ] || exit "$status"

    # 'tasks run' completes a task whose command exits 0, so fail one that the
    # agent left unsettled. A refusal means the agent settled it.
    if out=$(openboard --json tasks fail "$BOARD_TASK" \
        "the agent stopped without settling the task" 2>/dev/null); then
        echo "run.sh: the agent did not settle $BOARD_TASK, so it is now failed" >&2
        exit 1
    fi
    case $out in
        '{"error":{"code":"claim_lost"'* | '{"error":{"code":"claim_not_held"'*) exit 0 ;;
    esac
    printf 'run.sh: cannot tell whether %s was settled: %s\n' "$BOARD_TASK" "$out" >&2
    exit 1
}

if [ "${1-}" = --work ]; then
    work
    exit
fi

case ${1-} in
    '' | -*)
        echo "usage: run.sh CHANNEL [flags for 'openboard tasks run']" >&2
        exit 2
        ;;
esac
channel=$1
shift

out=$(mktemp "${TMPDIR:-/tmp}/openboard-run.XXXXXX")
trap 'rm -f "$out"' EXIT
stop='' pid=''

halt() {
    stop=$1
    [ -n "$pid" ] || return 0
    kill -TERM "$pid" 2>/dev/null || :
    pid=''
}
trap 'halt 143' TERM
trap 'halt 129' HUP
trap 'halt 130' INT

openboard agent declare --file "$dir/agent.json"

while [ -z "$stop" ]; do
    (trap '' HUP && exec openboard --json tasks run --ready "$channel" \
        --wait 10m "$@" -- sh "$dir/run.sh" --work) >"$out" &
    child=$! pid=$!
    [ -z "$stop" ] || halt "$stop"
    status=0
    wait "$child" || status=$?
    # A trapped signal ends 'wait' early.
    while kill -0 "$child" 2>/dev/null; do
        status=0
        wait "$child" || status=$?
    done
    pid=''
    [ -z "$stop" ] || break
    [ "$status" -ne 0 ] || continue
    case $(cat "$out") in
        '{"error":{"code":"timeout"'*) ;;
        '{"error":{"code":"claim_lost"'*) sleep 5 ;;
        *) exit "$status" ;;
    esac
done
exit "$stop"
