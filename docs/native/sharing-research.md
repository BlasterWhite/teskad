# Sharing a project's Teskad state: research

Status: research only, nothing implemented. Written against the code at `main` (December 2026).

Today nothing is shared. The board is `<project>/.teskad/board.json`, kept out of `git status` by an entry in the repository's `.git/info/exclude` (`git::exclude_locally`, called from `board.rs` `keep_out_of_git`). The repo's own `.gitignore` lists only the legacy `.hangar/`; the line 66 the ticket cites no longer exists. Memory is one `memory.json` in the app data directory. A second machine, or a second person, starts empty. That is why 37 tasks had to be re-imported by hand from a JSON export.

The fork is free and local, and the cloud account was removed. Any option that needs a Teskad server is excluded and is not evaluated below.

## 1. What the code does today

### Board (`crates/hangar-core/src/board.rs`)

- One `Board { tasks: Vec<Task> }`, written whole, pretty-printed, with `write_atomic` (temp file, fsync, rename). A real board here has 38 tasks and 135 comments and weighs 416 KB, so about 11 KB a task.
- `Task` fields: `id` (UUID v4), `title`, `description`, `column` (`todo|doing|review|done`), `priority: u8`, `assignee`, `labels`, `comments: Vec<Comment>`, `depends_on` (ids), `created_at`, `updated_at`, `order: f64`, and optional `doing_since`, `owns` (glob list), `attempts`, `blocked`, `progress`.
- `Comment { id, author, text, created_at }`. `author` is a free label such as `claude:pane-2` or `user`.
- Writers are serialized in-process per workspace (`BoardStore.writers`). Readers cache the parsed board keyed by a file `Stamp` (size, mtime, inode), so a replaced file is picked up by the next read.
- `shared_workspace()` resolves a linked git worktree to the main checkout. All workers, in all worktrees, read and write the one `board.json` in the main checkout. Nothing in the board lives on a worker's branch.
- Every read can write: `sweep_rechecks` rewrites the board when a blocked task's recheck date has passed.

### Memory (`crates/hangar-core/src/memory.rs`)

- One `Memory { entries }` for the installation, written whole to `memory.json`. Mine has 27 entries (about 21 KB of text) from four different projects.
- `MemoryEntry { id, title, content, tags, workspace, agent, created_at, updated_at }`.
- `workspace` is an absolute path on this machine, recorded as the origin of a write, not as a partition.
- Writes go through `upsert`, which matches on the normalized **title** (`title_key`), not on the id. Two machines that learn the same fact get two different ids and the same title.
- Limits: 1000 entries, 20,000 characters of content, 10 tags. An unreadable file is renamed aside (`quarantine`) rather than overwritten, because it is the only copy.

### The rest of the state

| State | Where | Shape |
|---|---|---|
| Workspaces, panes, layout, window bounds, settings | `state.json` in the app data dir (`hangar-engine/src/state/types.rs`) | `AppState { workspaces, folders, activeWorkspaceId, settings }`. Unknown keys are preserved in `extra`. |
| Per-workspace orchestration settings | `Workspace.orchestration` in `state.json` | `auto_merge`, `check_command`, `branch`, models, `batch_size`, `permission_mode`, `shared_build_cache`, and more |
| Saved commands, worktree hooks, MCP config, kits | `Workspace` in `state.json` | `saved_commands`, `worktree_hooks`, `mcp`, `kits` |
| Delivery "already passed" cache | `delivery-passed.json`, app data dir | Tree hashes the check passed on, 200 per repository |
| Phone uploads, annotations | `<project>/.teskad/uploads`, … | Binary files |
| Endpoint, tokens, accounts, usage | `endpoint.json`, `remote.json`, `account-usage.json`, `usage-stats-cache.json` | Secrets and counters |
| Activity log | `activity/YYYY-MM-DD.jsonl` | Append-only |
| Agent transcripts | `~/.claude` | Private conversations |
| Plans | no dedicated store found; plans are board tasks and committed docs (`docs/native/PLAN.md`) | — |

I did not read `hq/`, `activity/` or `kit-tabs.json` in depth. They are marked local below on their names and the files' placement, not on a full read.

## 2. What to share and what to keep local

### Share

| State | Share? | Notes |
|---|---|---|
| Board tasks: `title`, `description`, `column`, `priority`, `labels`, `depends_on`, `owns`, `created_at`, `order` | Yes | The core of the request. |
| Comments | Yes | Immutable once written, with a stable `id`. They merge as a union. |
| `blocked` (reason, `human_only`) | Yes | A teammate must see that a task waits for a person. `reminded` is local. |
| `assignee` | Yes, with care | A pane name means nothing on another machine. See the questions in section 6. |
| Project-level orchestration settings (`branch`, `auto_merge`, models, `batch_size`) | Maybe, as a separate file | Useful for a team. Needs trust rules, see below. |
| Memory entries the person marks as shared | Opt-in per entry | See the privacy discussion below. |

### Keep local, and why

| State | Why |
|---|---|
| `progress`, `attempts`, `doing_since`, `blocked.reminded` | Churn. They change every few minutes while a worker runs and say nothing useful to another machine. Dropping them from the shared form keeps history small. |
| Pane `id`, `name`, `session_id`, `port_base`, `shared_folder`, `node`, layout `tree`, `pins`, window bounds | They describe this machine's windows and processes. |
| Workspace `cwd`, `extra_roots`, `mobile_ports` | Absolute paths and ports differ per machine. |
| Tokens, `endpoint.json`, `remote.json`, account choices | Secrets, never in an exportable file. |
| `delivery-passed.json` | It vouches for what ran on this machine. Another machine's pass does not prove this one's. |
| Transcripts, uploads, usage, activity log | Private, large, or per-machine. |
| `check_command`, `saved_commands`, `worktree_hooks` | These are shell commands. If they arrive from a pulled branch they execute on the receiver's machine. They need an explicit "trust this project's commands" step before any sharing. |

### Memory and privacy

The current memory mixes four projects and records absolute paths. Sharing the file as it is would hand every project's notes to every collaborator and leak local paths. Entries are also keyed by title, so a merge keyed by id would duplicate. Any sharing of memory needs:

1. a per-entry scope (private by default, project-shared on request), and
2. a project identity to replace the `workspace` path, for example the normalized `origin` URL, or the hash of the root commit (`git rev-list --max-parents=0 HEAD`) when there is no remote.

## 3. The two constraints that decide most things

**All worktrees share one board file in the main checkout.** If `.teskad/board.json` were tracked on `main`, every board write by every worker would dirty the person's main checkout. Delivery lands branches on main and runs `git clean` and dirty-checks (`delivery.rs`), so a permanently dirty tracked file would fight it. Writes from workers never land on their own branch either, so they would not travel with the code. Tracking the board in `main` is therefore a bad fit, even before conflicts are considered.

**The format does not merge.** One JSON file rewritten whole, with an `order: f64` that changes on every drag, a Vec of tasks in file order, and `updated_at` touched by every action, means git sees a conflict whenever two machines change anything. A shareable form needs one record per task, a stable sort, and no churning fields.

## 4. The options compared

| | Effort | Offline | Conflicts | Privacy | Service dependency | Multi-machine | Multi-person |
|---|---|---|---|---|---|---|---|
| 1. GitHub Issues / Projects | High | No, API only | Easy at record level, but the mapping is lossy | Public or per-repo permissions; private memory cannot go here | GitHub | Yes | Yes, GitHub repos only |
| 2. JSON tracked in `main` | Low to start, high to make safe | Yes | Frequent unless the format changes | Everything in history, forever | None | Yes | Yes, but noisy |
| 3. Dedicated git ref or branch | Medium | Yes | Handled by our merge, git only transports | In history of the ref, not of `main` | None, any git remote | Yes | Yes |
| 4. Explicit export / import | Low | Yes | None, a human decides | Chosen by the person each time | None | Manual | Manual |
| 5. Syncthing / shared folder / CRDT | Low (folder), high (CRDT) | Yes | Whole-file conflicts, or heavy CRDT library | Stays on the person's own machines | None (Syncthing is peer to peer) | Yes | Poor |
| 6. Linear / Jira via MCP | High | No | The service decides | Third party | Yes | Yes | Yes |

### 4.1 GitHub Issues or Projects

The mapping against `Task`:

- Columns: Issues have open and closed. Four columns need labels (`teskad:doing`, `teskad:review`) or a Projects v2 board, which is a different API (GraphQL) with its own limits.
- `priority: u8`, `order: f64`, `owns`, `depends_on`, `attempts`, `progress`, `blocked`: no native field. They would live in labels or in a machine-readable block in the issue body, which contributors then see and may edit by accident. Issue dependencies exist but are not the same as `depends_on` ids.
- Comments: `author` is a free label. Through `gh` or the API every comment is posted as the authenticated GitHub user, so "agent Nora" versus "the person" is lost unless a prefix is added to the text.
- Rate limits: 5,000 REST requests an hour for an authenticated user, plus secondary limits on creating content. The orchestrator reads every board every few seconds (`BoardStore.read`), so reads must stay on a local cache. Writes by parallel workers, mirrored one by one, would hit the content-creation limit.
- Offline: not possible without a local queue, which is a sync engine anyway.
- Not GitHub: no use for GitLab, Gitea or a repo with no remote. `gh` exists on this machine, but that is a property of this machine.
- Noise: agents opening, commenting and closing issues notify every watcher of the repo and fill the issue tracker of real contributors.

It is useful as an optional one-way bridge (export a task as an issue, import issues as tasks). It is a poor source of truth.

### 4.2 JSON tracked in the project

Described in section 3: the shared checkout and the whole-file format both work against it. If the format changed to one file per task (`.teskad/board/<id>.json`, sorted keys, no churning fields), merges between branches would become tractable. But the file location, the shared-root resolution and delivery's clean checks stay a problem, and the board history lands in `main`'s log. Tasks carry long comments (about 11 KB each here), so the history grows quickly.

### 4.3 A dedicated ref

Store the shared state as a commit tree under a ref such as `refs/teskad/state`, written with plumbing (`git hash-object`, `mktree`, `commit-tree`, `update-ref`), without any checkout. Nothing appears in `git status`, in `git log` of `main`, or in branch lists. It travels with an explicit refspec (`git push origin refs/teskad/state`, `git fetch origin refs/teskad/state:refs/teskad/remote`). It works with GitHub, GitLab, Gitea or a bare repository over SSH, offline, with no new service.

Merging is ours to write, and it can be small and exact:

- one file per task, one file per comment (or an append-only comments file keyed by comment id);
- per task, take the fields from whichever side has the later `updated_at`, union `labels`, union comments by id, and keep `column` from the later side;
- `order` is re-derived at read time when two tasks collide.

Costs: a sync command or a timer, a conflict story for `column` when two people move the same card, and some hosts hide non-branch refs in their UI (GitHub keeps them but does not show them). Some CI setups do not fetch custom refs, which is fine since nothing there needs them.

A branch named `teskad/state` is simpler to see and to debug, but it appears in every branch list, in pull request pickers, and in `git branch -a` for the whole team. The ref is quieter. This is a taste question to settle with the person.

### 4.4 Explicit export and import

`teskad export` writes a versioned bundle (`{ "format": 1, "tasks": [...], "memory": [...] }`) and `teskad import` merges it by id, newest `updated_at` winning, comments unioned. It is a day or two of work, needs no design decision about git, and covers the 37-ticket case exactly. It is also the format the other options need underneath, because the shared form of a task has to be defined once.

### 4.5 Syncthing, a shared folder, a CRDT

- A synced folder holding `.teskad/` works today for one person on two machines with no code, since `write_atomic` renames over the file and the `Stamp` cache sees the change. When both machines edit before syncing, Syncthing keeps a `.sync-conflict` copy of the whole file and one side's changes are lost until someone merges by hand. Not suitable for several people, and not suitable while workers write continuously.
- A CRDT (Automerge, Yjs) would remove the conflict problem, at the cost of a new dependency, a new on-disk format, and a transport that still has to be chosen. Per-task last-writer-wins plus a comment union (option 3) covers what this board needs.
- Hangar nodes (`docs/native/nodes.md`) already let one desktop drive a board on another machine over SSH. That is remote control, not sharing, but it is the existing answer for one person with a second machine that stays on.

### 4.6 Linear, Jira, Notion and other services through MCP

These connectors exist in the tooling, so they are technically reachable. They are accounts on third-party services, with no offline use, authentication per person, and models of "issue" that do not carry `owns`, `depends_on` ids or agent authorship. They also push the project's task text to a vendor. I would offer them, if ever, as an import or export target like GitHub, not as the store.

## 5. Recommendation

Start with option 4, build option 3 on top of it, and treat option 1 and 6 as optional bridges later.

Reasoning: the shared form of a task is the hard part, and the export bundle forces it to be defined. Once it exists, the git ref is a transport for the same records, not a second design. It fits a solo person with several machines and a team alike, needs no service, and keeps `main` clean, which matters because every worker writes to the shared board in the main checkout.

Do not track `board.json` in `main` and do not add a server. Syncthing remains a valid answer to one person today, with the caveat about conflict files.

### Proposed tickets

1. **Shared task form and bundle format.** Define `teskad-state/1`: per-task record without `progress`, `attempts`, `doing_since`, `blocked.reminded`; sorted keys; comments with ids. Add a pure Rust module with `to_shared(Task)` and `merge(local, remote)` and unit tests on conflicting edits (same field on both sides, comment on both sides, task deleted on one side).
2. **`teskad export` and `teskad import`.** CLI command and a menu entry. Import merges by id, reports what it added, updated and skipped, and never deletes.
3. **Deletions.** Decide how a deleted task travels (a tombstone record with `deleted_at`). Without it a merge brings deleted tasks back.
4. **Project identity.** A stable id for a project across machines (normalized `origin` URL, else root commit hash), stored in the bundle and used to match memory entries to projects.
5. **Memory scope.** Add a `scope` (`private` or `project`) to `MemoryEntry`, default `private`, with `#[serde(default)]` so existing files read as before. Replace the shared form's `workspace` path by the project id. Merge by `title_key`, not by id. Export includes only `project` entries.
6. **State ref store.** Read and write the shared form under `refs/teskad/state` with git plumbing, no checkout; a `teskad sync` command that fetches, merges, writes, pushes. Behaves cleanly with no remote (local ref only) and when the push is rejected (fetch, merge, retry once).
7. **Sync triggers and status.** Manual first; then on app start and after a board write, debounced, with a visible "last synced" and a clear message when offline. The orchestrator's every-few-seconds read must keep using the local file and never wait on the network.
8. **Shared project settings, behind trust.** A `.teskad/project.json` (or an entry in the ref) for `branch`, `auto_merge`, models, `batch_size`. Anything that runs a command (`check_command`, `saved_commands`, `worktree_hooks`) is shown to the person and needs their approval on each change from another author.
9. **Optional bridges.** One-way GitHub Issues export and import through `gh`, if asked. Same for Linear or Jira.

Tickets 1 to 3 are the minimum and are useful on their own. Ticket 6 depends on 1, 3 and 4.

## 6. Questions for the person

1. **Who is this for?** One person on several machines, or a team? Solo makes option 3 optional (a synced folder or nodes may be enough). A team makes it the main path.
2. **Memory: share it or not?** If yes, only entries marked shared, or the whole file? The current memory holds notes from four unrelated projects with absolute paths, so the whole file is a bad idea.
3. **Visible or hidden?** A ref (`refs/teskad/state`) is quiet but less discoverable. A branch (`teskad/state`) is visible to everyone. Which does the project want?
4. **Who may write project settings?** Are commands in `check_command` and `worktree_hooks` ever allowed to arrive from a teammate, and under what confirmation?
5. **Assignees.** Should `assignee` (a pane name such as `claude:pane-2`) be shared, dropped, or replaced by the person's name?
6. **History.** Is it acceptable that task text, including comments by agents, is kept forever in the git history of the ref, and pushed to a public remote if the repository is public?
7. **Deletions.** Should a task deleted on one machine disappear everywhere, or only locally until the other side also deletes it?
8. **GitHub bridge.** Is a one-way export to Issues wanted for visibility to outside contributors, or is the board strictly internal?
