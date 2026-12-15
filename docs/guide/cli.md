# The `teskad` command line

[← Teskad](../../README.md) · [Guide](README.md)

Besides opening the app, the `teskad` binary can ask a Teskad that is already running about its
workspaces, panes, board and worktrees, and type into a pane. Nothing opens a window. The commands match
`teskad-node`'s, so the two binaries read alike.

```bash
teskad workspaces
teskad panes --workspace teskad
teskad send Luna "run the tests again"
teskad board --column doing
```

## Opening a folder

```bash
teskad .
teskad ~/code/shop --name Boutique
```

`teskad <folder>` opens a folder as a workspace. If a workspace already sits on that folder, it
comes to the front. If not, Teskad makes one the way the new workspace dialog does: one pane
running the orchestrator's agent, or a shell when no agent is installed. The same folder is never
added twice, even when the saved workspace reaches it through a link.

- With Teskad closed, it starts on that workspace.
- With Teskad open, the running window switches to it and the command prints one line and returns
  with code 0. No second copy starts, so nothing else writes `state.json`.

`.`, relative paths, paths with spaces and links to folders all work: the folder is turned into an
absolute path with links followed before anything else happens. A path that does not exist, or a
file, prints a message on stderr and exits with code 1.

| Option | Effect |
| --- | --- |
| `--name <name>` | Name of the workspace when it is made. The folder's name by default. A workspace that already exists keeps its name. |
| `--no-orchestrator` | Make it with a shell instead of an orchestrator. |

Both are the options of `teskad-node workspace add`. They only go with a folder.

If you start `teskad <folder>` twice within the first second of an app launch, before the app has
written its endpoint file, you get two apps, as with any second `teskad`. After an update, Teskad
relaunches with the same arguments from the same folder, finds the workspace it made and brings it
to the front.

## How it reaches the app

The running app writes its port and a token to `~/.teskad/endpoint.json` at each launch. The
commands read that file and call the app's local API on `127.0.0.1`. The token is the one meant
for processes Teskad did not start: it is not a pane's, so a command you run is never taken for
an agent. The tokens in a pane's environment are not used, even if you run `teskad` from inside
a pane.

If the app is not running, every command prints `teskad: Teskad is not running: start it, then
try again` on stderr and exits with code 1. An error from the app (an unknown pane, say) is
printed the same way, with the same code.

`send` goes through the same route agents use for pane control, so it is refused while
*Pane control* is off in Settings › General › Agents. The app's message says so.

## Commands

### `teskad workspaces [--json]`

Every workspace with its panes and what each one is doing.

```
w-1  teskad *  /home/m/teskad  [open]
    p-1  Nora (claude)  working
    p-2  Luna (claude)  running
```

`*` marks the active workspace. The state in brackets is `open`, `closed` or `asleep`. A pane
shows its activity (`working`, `waiting`, `yours`, `idle`) when the app can tell, and otherwise
`running`, `stopped` or `asleep`.

### `teskad panes [--workspace <name|id|folder>] [--json]`

The panes as a table, with their workspace. Without `--workspace`, the panes of every workspace.

### `teskad send <pane> <text…>`

Types the text into a pane and presses Enter, as if at its keyboard. The words are joined with
spaces; quote the text if the shell would change it.

`<pane>` is a pane's name (case ignored) or its id, in any workspace. A name that matches no
pane, or matches panes in more than one workspace, is an error that lists the candidates; use
the id then. Nothing is sent in either case. If the pane's workspace was closed or asleep, the
app starts it and asks you to send again in a few seconds.

### `teskad board [--workspace <name|id|folder>] [--column todo|doing|review|done] [--json]`

The task board, one section per column, in board order. Each task shows its short id, its
priority, its title, and, when there are any, its assignee, its reported progress and what it is
blocked on.

Without `--workspace`, the workspace is the one whose folder contains the current folder (the
deepest one when workspaces are nested). If there is none, the command says so and asks for
`--workspace`.

### `teskad worktrees [--workspace <name|id|folder>] [--json]`

The git worktrees of a workspace, in three groups:

- **Merged**: the branch is already on the main checkout. Each one says whether it is safe to
  clean, or why it stays.
- **Not merged**: commits the main checkout does not have. You see how many, the date of the
  last one and the number of uncommitted files.
- **Orphans**: git still lists them but their folder is gone.

Every line carries the size on disk. Sizes are measured in the background, so the command may
wait a few seconds for them. `--workspace` works as for `board`.

A worktree is *safe to clean* when its branch is merged and has at least one commit of its own,
it has no uncommitted file, it is not locked, and no pane of Teskad is open in it (or in a
folder under it). Orphans are safe too. This one rule is shared by the *Clean up merged…*
button of the Worktrees panel, the orchestrator's tools and the commands below.

### `teskad worktrees clean [--yes] [--include-unmerged] [--workspace <name|id|folder>]`

Removes the worktrees that are safe to clean, with their branch (deleted only if it is merged),
and forgets the orphans. It lists them with their sizes and asks `[y/N]` first. `--yes` skips
the question. Nothing else is removed: a worktree that changed since the list was read is left
alone, and the command says why.

`--include-unmerged` then goes through the worktrees that are not merged, one at a time. For
each it prints the commits that would be lost (and the uncommitted files, if any) and waits for
you to type `delete`. Anything else keeps it. A worktree with a pane open in it, or locked, is
skipped. `--yes` never answers for you here. The command also refuses to run this part without
a terminal to ask on, and in that case removes nothing at all.

Nothing is cleaned on a schedule: the removals happen when you run this, when you use the
panel, or when the workspace's orchestrator calls `worktree_cleanup`, which can remove only
what is safe to clean. The Orchestration panel shows a line such as "3 finished worktrees,
1.2 GB" with a *Clean up…* button when there is something to remove; it opens the panel's
cleanup, where you tick what goes.

## Scripting with `--json`

`workspaces`, `panes`, `board` and `worktrees` take `--json` and print one JSON document on stdout. Keys are
only added, never renamed.

```json
{
  "workspaces": [
    {
      "id": "w-1", "name": "teskad", "cwd": "/home/m/teskad",
      "active": true, "open": true, "asleep": false,
      "panes": [
        { "id": "p-1", "name": "Nora", "agent": "claude", "cwd": "/home/m/teskad",
          "running": true, "activity": "working" }
      ]
    }
  ]
}
```

`panes --json` prints `{ "panes": [...] }`, each pane with the same fields plus
`"workspace": { "id", "name" }`. `board --json` prints `{ "workspace": { "id", "name", "cwd" },
"tasks": [...] }`; a task has the fields of the board's own API (`id`, `title`, `column`,
`priority`, `assignee`, `labels`, `progress`, `blocked`…). `activity` is `null` when the app
cannot tell.

`worktrees --json` prints the app's own answer: `target`, then `merged`, `unmerged` and `orphans`
lists whose entries have `id`, `path`, `branch`, `safe`, `reason`, `locked`, `dirty`, `held`,
`ahead`, `commits`, `head`, `lastCommit`, `sizeBytes` and `sizePending`, and a `summary` with the
number of cleanable worktrees and their size. `sizeBytes` is `null` while `sizePending` is true.

Task deletion and closing a pane are not available from the command line.
