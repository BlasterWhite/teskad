# The `teskad` command line

[← Teskad](../../README.md) · [Guide](README.md)

Besides opening the app, the `teskad` binary can ask a Teskad that is already running about its
workspaces, panes and board, and type into a pane. Nothing opens a window. The commands match
`teskad-node`'s, so the two binaries read alike.

```bash
teskad workspaces
teskad panes --workspace teskad
teskad send Luna "run the tests again"
teskad board --column doing
```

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

## Scripting with `--json`

`workspaces`, `panes` and `board` take `--json` and print one JSON document on stdout. Keys are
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

Task deletion and closing a pane are not available from the command line.
