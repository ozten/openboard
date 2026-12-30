# Notes for Claude Code

`run.sh` starts one [headless](https://code.claude.com/docs/en/headless) run
for each task:

| Flag | Why |
|---|---|
| `-p "<prompt>"` | Runs the prompt, then exits. Nobody is there to answer. |
| `--permission-mode acceptEdits` | Lets it edit files in the project directory. |
| `--allowedTools ...` | Lets it run these board commands without asking. |
| `--disallowedTools ...` | Refuses `--url` and `--login`, which would send the token elsewhere or use another login. |

`openboard` itself refuses to send a `BOARD_TOKEN` that names a board to
another one, unless `BOARD_FINGERPRINT` pins it, so the `--url` rule is a
second layer. Older tokens that name no board are not covered, so the rule
still matters.

Deny rules win over allow rules. They match text, so they reduce mistakes but
are not a security boundary, and a reply that mentions `--url` or `--login` is
refused too.

A run cannot ask for permission, so a command that needs it is refused. See
the [permission rules](https://code.claude.com/docs/en/permissions). Rules in
your own and the project's settings files apply too, so check what those
already allow.

## Let it run your project's commands

The default list lets the agent use the board, not build or test. Add each
command it needs to `agent()` in `run.sh`:

```sh
        "Bash(cargo test *)" \
        "Bash(cargo clippy *)" \
        "Bash(openboard read *)" \
```

A test command runs code from the project, which the agent can edit. Allowing
one therefore lets it run code of its own. Use a virtual machine or container
if that matters.

**Do not use `Bash(openboard *)`.** It also allows
`openboard tasks run <id> -- <any command>`, which runs anything, and the
commands that make tokens.

The rules match the start of a command, so a flag before the verb, such as
`openboard --json read`, is refused. `worker.md` tells the agent so.

## What a task can leave behind

`acceptEdits` also approves `mkdir`, `touch`, `rm`, `rmdir`, `mv`, `cp` and
`sed` inside the directory, without asking. A task can leave changes that
steer later tasks, for example in `CLAUDE.md` or in a script that a hook
calls. The loop never resets the clone. After tasks from people you do not
fully trust, review or reset it before the next one. Run the worker in a
virtual machine or container.

## Cost

`tasks run` renews the lease for as long as the agent runs, so nothing stops
a long run. To cap one task's cost, add `--max-budget-usd <amount>` to
`agent()`. It limits what one run spends on API calls.

## The project's own configuration

`claude -p` runs the hooks in a project's `.claude/settings.json` and starts
the servers in its `.mcp.json`, without the trust prompt. Run the worker only
in a repository you trust.

## The skill file

The worker does not need it: `worker.md` says what a worker must do. For the
rest of the CLI, install it for your user:

```sh
openboard skill --install ~/.claude/skills
```

## Features and board commands

| In an interactive session | For a worker |
|---|---|
| Asking the user a question | `openboard reply`, then `openboard tasks block ... --kind needs_input` |
| Asking for permission | The same, naming the command it needs |
| The todo list | Milestones as replies in the task's thread |
| The final answer | `openboard tasks complete <id> "<one line result>"` |
| Giving up | `openboard tasks fail <id> "<reason>"` |
| `CLAUDE.md` | Project rules, as usual. Board text does not override them. |
