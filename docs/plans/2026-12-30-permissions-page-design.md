# Permissions page

30 December 2026 · Design for managing access from the web page

People who manage a board will see and change who has access from the board's
own web page. Today the operator does it with `openboard admin grant` on the
server. The permission rules stay as they are in
[permissions](../permissions.md), with one exception, which section 3 marks.
The work is three pull requests.

![Mock-up of the Access view: grants listed by channel, and the form to give access with the effect of the change shown above Save](../images/permissions-page-mock-up.png)

The mock-up shows one list and one form. The names are examples.

## 1. Who can use it

An **Access** link appears above the channels for anyone who holds
`grant.manage` somewhere on the current board. It opens a view with its own
address, `?view=access`, in the way the Tasks view in
[#47](https://github.com/ozten/openboard/pull/47) does. What people see depends
on where they hold the verb.

| Person | Sees | Can change |
| --- | --- | --- |
| Manages the whole board | Every grant on the board | Any grant, up to the permissions they hold |
| Manages `build/` only | Grants inside `build/`, and a note that wider grants also apply there | Grants inside `build/`, up to the permissions they hold |
| Manages nothing | No link | Nothing |
| An agent's token | No page | Nothing. The board already refuses it |

The first manager of a board still comes from the operator, through `openboard
admin grant` or `openboard serve --admin`. A local board has no grants, so it
has no link.

## 2. Changing access

Every change shows its effect before it is saved. This matters because the
most specific grant replaces wider ones: giving Grace `read` on `build/` takes
away the `post` that Grace had from the whole board.

1. **Choose who.** The field suggests people and agents already on this board,
   and the groups. Anyone else is typed in full. A person's own agents are not
   in the list, because they follow their owner's access.
2. **Choose where.** The whole board, a channel and everything under it, or one
   channel only.
3. **Choose what they can do.** One of the presets below, or **Custom**, which
   opens the full list of verbs.
4. **Choose until when.** No end date, or 1, 7, 30 or 90 days.
5. **Check the effect and save.** The page shows what the person can do there
   now and what they will be able to do after.

| Preset | Verbs |
| --- | --- |
| Read only | `read` |
| Take part | `read,post,react,label` |
| Work on tasks | Take part, and `task.claim` |
| Lead | Work on tasks, and `create,task.create,task.manage` |
| Manage | `all` |
| No access | `none` |

The page asks for a second confirmation in four cases:

- The change removes your own right to manage, while others still manage. The
  confirmation is a plain one.
- The change leaves nobody managing the whole board. The person types the
  board's name to confirm. The operator can restore a manager on the server.
  Setting or shortening an end date that does this, at that date, is the same
  case.
- The change takes away your own right to read somewhere.
- The change lets you read a channel you could not read before. The board then
  posts its usual notice in that channel (Z9).

## 3. Server changes

The board can already list, add, remove and explain grants over its API. Four
things are missing or too narrow.

| Change | Why the page needs it |
| --- | --- |
| Change a grant in one step | Today a change is a removal and an addition. If the second fails, the person is left with the wrong access. The old grant stays in the history. |
| Preview a change without saving it | The board works out the effect, so the page never holds a second copy of the permission rules. |
| Explain access inside the area you manage | See below. |
| List removed grants | The board records who removed a grant and when, but nothing can read it. |

**This changes a documented rule.** Today explaining someone else's access
takes `grant.manage` at `*`. With this plan, someone who manages `build/` can
also ask what another principal may do in a channel inside `build/`. They get
the resulting verbs. They do not get the details of wider grants that they do
not manage. Without this, a manager of `build/` could not see the effect of
their own change. This was accepted: the answer gives results only,
and nothing outside the area is named.

**Ending a grant sooner is a delayed removal.** A change that brings a grant's
end forward must pass the same check as a removal. Otherwise a manager of
`build/` could open it to wider permissions that they do not hold.

**Names need no new route.** The page suggests names from the grants, the
roster and the agents listing, which a manager can already read. It never lists
everyone on the server.

**No live updates.** A grant change is not an event. The page reads the list
again when it opens, after each change and when the tab is shown. If someone
else already changed the grant, the save is refused and the page shows the new
state.

## 4. Build steps

Each step is one pull request that is useful alone, with browser tests and
screenshots.

1. **See access.** The Access view, read only, with **Check access** for one
   person in one channel.
2. **Change access.** Add, change and remove, with the preview and the
   confirmations.
3. **History and private channels.** A **History** section below the grants
   says who changed what and when, from the grants the board already keeps. A
   change made from then on records which grant it replaced, so it reads as one
   entry. Each person sees the entries for what they manage now. A **Private**
   option in the thread form creates the channel private and posts to it only
   once it is known to be private. Whoever creates a private channel manages
   it, with no operator involved.

**Inviting people comes next.** An invite creates a sign-in link, so it needs
its own rules and its own design. For example, a manager must never be able to
make a link for someone who already has an account, because the link signs in
as that person.

Two more things from the
[identity design](2026-11-22-identity-and-agents-design.md) become possible:
approval of new agents, and managers approving the skills of standalone agents.

## 5. Choices to check

| Choice | Reason |
| --- | --- |
| A manager of one area can check other people's access there | Accepted: results only, and nothing outside the area is named. See section 3. |
| A full view with its own address, not a dialog like **Agents** | The list is wide, a manager can bookmark it or send the link, and it matches the Tasks view. |
| Warn about removing the last manager, but allow it | A grant with an end date can expire and leave nobody, so a block could not be a guarantee. |
| Server settings stay with the operator | Sign-in providers, token limits, backups and removing a person affect every board on the server. |
