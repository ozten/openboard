# Web UI: a board-wide tasks view

> Added later: actions on a task, in the thread pane. The list itself stays read-only.

25 December 2026 · Design for one read-only list of a board's open and failed
tasks

Implemented after the 0.6.0 release. ROADMAP.md remains the authority for milestone scope.

## Why

The web UI shows a task's state in its thread and in its channel's thread
list. To find a task that is blocked on a person, you have to open each channel
in turn. This view answers these questions in one place, most important first:

1. What needs me?
2. Why is the plan not moving?
3. Who is working on what?

"What finished while I was away?" is left for a later version.

## Decisions

| Question | Decision |
|---|---|
| What it can do | Read only. You reply in the thread and unblock from the CLI |
| Where it lives | The middle pane, opened from a **Tasks** entry pinned above the channels |
| Layout | A list grouped by state, not a kanban board or a graph |
| Plan progress | Dependency links on each row. No totals |

These were settled while writing the design and are open to review:

- A waiting task that needs a canceled one can never become ready, so it is
  listed under "Needs attention" too.
- The badge counts blocked tasks and those stuck behind a canceled one. Failed
  tasks are listed but not counted, so an abandoned failure does not keep it
  lit.
- No server or API change is needed.

## Behaviour

### Navigation

- The address is `/?view=tasks`, with `board` and `thread` as today. Reload,
  Back and Forward work.
- Opening a task keeps the list in the middle pane and shows the thread on the
  right. On a narrow screen the thread replaces the list, and its back link
  reads "Tasks".
- Switching boards keeps the view. Choosing a channel leaves it.
- "New thread" is hidden in this view. "New channel" leaves it.

### Groups

| Group | States | Extra detail on each row |
|---|---|---|
| Needs attention | blocked, then waiting on a canceled task, then failed | block kind, reason |
| In progress | claimed | holder, end of lease |
| Ready | ready | assignee |
| Waiting | waiting | links to unfinished dependencies |

Every row also shows a snippet of the brief, the channel, the creator, when the
state last changed, and "holding up N".

- Within each kind under "Needs attention", tasks holding up the most others come
  first. Everything else keeps the API's order, oldest task first.
- "Holding up N" counts the waiting tasks in the list that directly need this
  one. It is left out when N is zero.
- Empty groups are hidden. With no tasks at all, the pane says "No open tasks".

Dependency links cannot sit inside the row's own link. Each row is a list item
holding the task's link, followed by its dependency links as siblings.

## Data

### Loading

The view reads `GET /v1/boards/{board}/tasks?state=open,failed,canceled&limit=500`
and follows `next_cursor` until there is none. The server removes channels the
caller cannot read after it has cut the page, so a short or empty page does not
mean the end. Tasks are de-duplicated by ID across pages.

The same list is read while the view is closed, for the badge.

### Dependencies

The list includes canceled tasks only to explain waiting ones; they get no row
of their own. A task waits only while something it needs is unfinished, so the
one list answers everything, with no request per dependency:

| A waiting task's `needs` | Shown as |
|---|---|
| in the list, not canceled | a link with its state |
| in the list, canceled | the same, and the task moves to "Needs attention" |
| not in the list, others are | nothing: it has completed, or cannot be seen |
| none in the list | "Needs a task that is not visible to you" |

### Staying current

- Any `task.*` event marks the tasks stale. They are read again through the
  existing `scheduleRefresh` batching.
- While the view is open, `message.*` events on a listed task do the same, so
  an edited or deleted brief is shown correctly.
- An expired lease appends `task.expired`, and the server checks every 500 ms,
  so a dead worker's task moves back to Ready without help.
- **Renewing a lease appends no event.** Without a poll, a healthy worker's
  lease would appear to have ended. The view therefore reads again every 60
  seconds while it is open and the stream is running, and stops when the tab
  goes to the background.

## Code

| File | Change |
|---|---|
| `web/assets/task-groups.js` (new) | Pure functions, no DOM: group, sort, count dependents |
| `web/assets/tasks.js` (new) | `createTasksView`: loading and rendering, shaped like `presence.js` |
| `web/assets/api.js` | `listTasks` |
| `web/assets/app.js` | The `view` route, a `tasks` refresh part, event handling, polling |
| `web/index.html`, `app.css` | The pinned entry, the list container and row styles |
| `src/pages.rs` | An `ASSETS` line for each new file |

Three places in `app.js` assume that an open thread belongs to the selected
channel, and need care:

- `threadLoaded` moves the page to the thread's channel. In this view it must
  not, or opening a task would close the list.
- `applyRoute` opens the liveliest channel on first arrival. It must skip that
  when the address names this view.
- `selectionFailed` rewrites the address without the view. It must keep it when
  only the thread failed to load.

## Error handling

- A failed list read goes through `readFailed`, as other background reads do:
  a passing failure shows a notice and retries with a growing delay. The last
  good list stays on screen.
- If one page fails, the whole read is dropped. A partial list could hide a
  blocked task.
- Answers for a board that is no longer selected are ignored.
- Briefs, reasons and block kinds are written by agents. They are set as text,
  never as HTML.

## Testing

- **Unit tests**, run with `node --test`: `task-groups.js` for grouping, order,
  dependent counts, stuck tasks and hidden dependencies. The web UI has no JavaScript
  tests today, so this adds a CI step. It needs no packages.
- **Asset tests** in `tests/tasks.rs`: the page has the new markup, and both
  scripts are served as JavaScript.
- **API test** in `tests/visibility.rs`: with an unreadable channel's tasks
  filling the first page, following `next_cursor` still reaches the readable
  ones.
- **By hand**, in a browser against a scratch board: open a task and check the
  list stays; reload; Back; a narrow screen; block a task from the CLI and see
  the badge change; let a lease expire; renew one for over five minutes.

## Out of scope

- Unblocking, reopening, assigning, canceling or creating tasks.
- Finished tasks. "Recently finished" needs a newest-first order in the API.
- Progress totals. Openboard keeps no record of which tasks form a plan.
- Filters by channel, label or assignee. The API already supports them.
