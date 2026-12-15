//! `teskad worktrees`: the worktrees of a workspace, and their cleanup.
//!
//! Like `workspaces` and `board`, it asks the running app over its local API
//! (`remote::App`, the outside token): no window opens, and the rule for what
//! is safe to remove is the app's (`hangar_core::worktree_sweep`), never
//! decided here.
//!
//! - `teskad worktrees [--json]` lists them: merged, unmerged, orphans, with
//!   sizes and why a worktree is not safe.
//! - `teskad worktrees clean` removes what is safe (and prunes the orphans)
//!   after `[y/N]`, or at once with `--yes`.
//! - `teskad worktrees clean --include-unmerged` goes on to the unmerged ones,
//!   one at a time: the commits that would be lost are printed, and each needs
//!   the word `delete` typed. `--yes` does not apply to them, and without a
//!   terminal to answer on the command refuses: an unmerged worktree is only
//!   ever removed by someone who read what is lost.

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

use clap::{Args as ClapArgs, Subcommand};
use serde_json::{Value, json};

use super::remote::{self, App};

#[derive(ClapArgs, Debug)]
pub(crate) struct Args {
    /// The workspace (name, id or folder); the one of the current folder by default
    #[arg(long, value_name = "NAME|ID|FOLDER", global = true)]
    workspace: Option<String>,
    /// Print JSON instead of a table
    #[arg(long)]
    json: bool,
    #[command(subcommand)]
    command: Option<Sub>,
}

#[derive(Subcommand, Debug)]
enum Sub {
    /// Remove the worktrees that are safe to remove (merged, clean, unlocked, no pane open)
    Clean(CleanArgs),
}

#[derive(ClapArgs, Debug)]
pub(crate) struct CleanArgs {
    /// Do not ask before removing the safe ones (never applies to unmerged ones)
    #[arg(long, short = 'y')]
    yes: bool,
    /// Also offer the unmerged worktrees, one by one, with the commits that would be lost
    #[arg(long)]
    include_unmerged: bool,
}

pub(super) fn run(args: Args) -> ExitCode {
    let outcome = match &args.command {
        None => list_text(&args),
        Some(Sub::Clean(clean)) => return clean_command(&args, clean),
    };
    remote::finish(outcome)
}

// ---------------------------------------------------------------------------
// What the app is asked
// ---------------------------------------------------------------------------

/// The three calls, so that the flow can be tried against a fake.
trait Backend {
    fn list(&self) -> Result<Value, String>;
    fn clean(&self, ids: &[String]) -> Result<Value, String>;
    fn remove_unmerged(&self, id: &str, head: &str) -> Result<Value, String>;
}

struct Running {
    app: App,
    cwd: String,
}

impl Running {
    fn connect(workspace: Option<&str>) -> Result<Running, String> {
        let app = App::connect()?;
        let listed = app.workspaces()?;
        let ws = match workspace {
            Some(name) => remote::resolve_workspace(&listed, name)?,
            None => {
                let here =
                    std::env::current_dir().map_err(|err| format!("current folder: {err}"))?;
                remote::workspace_of_folder(&listed, &here.to_string_lossy()).ok_or_else(|| {
                    format!(
                        "no workspace of Teskad contains {}: name one with --workspace. {}",
                        here.display(),
                        remote::known_workspaces(&listed)
                    )
                })?
            }
        };
        let cwd = ws.cwd.clone();
        Ok(Running { app, cwd })
    }

    fn path(&self, route: &str) -> String {
        let sep = if route.contains('?') { '&' } else { '?' };
        format!("{route}{sep}cwd={}", remote::encode(&self.cwd))
    }
}

impl Backend for Running {
    fn list(&self) -> Result<Value, String> {
        // The sizes are measured in the background: this is not a loop, so it
        // may wait a few seconds for them.
        self.app.get(&self.path("/api/worktrees?wait=true"))
    }

    fn clean(&self, ids: &[String]) -> Result<Value, String> {
        self.app.request(
            "POST",
            &self.path("/api/worktrees/clean"),
            Some(json!({ "ids": ids })),
        )
    }

    fn remove_unmerged(&self, id: &str, head: &str) -> Result<Value, String> {
        self.app.request(
            "POST",
            &self.path("/api/worktrees/remove-unmerged"),
            Some(json!({ "id": id, "head": head })),
        )
    }
}

// ---------------------------------------------------------------------------
// What the app answers, read
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct Item {
    id: String,
    path: String,
    branch: Option<String>,
    safe: bool,
    reason: Option<String>,
    dirty: Option<u64>,
    held: bool,
    locked: bool,
    ahead: Option<u64>,
    commits: Vec<String>,
    head: Option<String>,
    last_commit: Option<String>,
    size: Option<u64>,
}

fn items(overview: &Value, group: &str) -> Vec<Item> {
    let text = |value: &Value| value.as_str().map(str::to_string);
    overview[group]
        .as_array()
        .map(|all| {
            all.iter()
                .map(|entry| Item {
                    id: text(&entry["id"]).unwrap_or_default(),
                    path: text(&entry["path"]).unwrap_or_default(),
                    branch: text(&entry["branch"]),
                    safe: entry["safe"].as_bool().unwrap_or(false),
                    reason: text(&entry["reason"]),
                    dirty: entry["dirty"].as_u64(),
                    held: entry["held"].as_bool().unwrap_or(false),
                    locked: !entry["locked"].is_null(),
                    ahead: entry["ahead"].as_u64(),
                    commits: entry["commits"]
                        .as_array()
                        .map(|all| all.iter().filter_map(text).collect())
                        .unwrap_or_default(),
                    head: text(&entry["head"]),
                    last_commit: text(&entry["lastCommit"]),
                    size: entry["sizeBytes"].as_u64(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// « 1.2 GB », « 340 MB », « 12 KB ».
fn human(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn size_of(item: &Item) -> String {
    item.size.map_or_else(|| "…".to_string(), human)
}

fn total(items: &[&Item]) -> String {
    let known: u64 = items.iter().filter_map(|item| item.size).sum();
    let more = items.iter().any(|item| item.size.is_none());
    format!("{}{}", human(known), if more { "+" } else { "" })
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

// ---------------------------------------------------------------------------
// The list
// ---------------------------------------------------------------------------

fn list_text(args: &Args) -> Result<String, String> {
    let overview = Running::connect(args.workspace.as_deref())?.list()?;
    Ok(if args.json {
        remote::pretty(&overview)
    } else {
        table(&overview)
    })
}

fn table(overview: &Value) -> String {
    let target = overview["target"].as_str().unwrap_or("the main checkout");
    let mut out = Vec::new();
    let merged = items(overview, "merged");
    let unmerged = items(overview, "unmerged");
    let orphans = items(overview, "orphans");
    if merged.is_empty() && unmerged.is_empty() && orphans.is_empty() {
        return "No worktree besides the main checkout.".into();
    }

    let mut section = |title: String, rows: Vec<String>| {
        if rows.is_empty() {
            return;
        }
        if !out.is_empty() {
            out.push(String::new());
        }
        out.push(title);
        out.extend(rows.into_iter().map(|row| format!("  {row}")));
    };

    section(
        format!("MERGED into {target} ({})", merged.len()),
        merged
            .iter()
            .map(|item| {
                let state = match (&item.reason, item.safe) {
                    (_, true) => "safe to clean".to_string(),
                    (Some(reason), _) => format!("kept: {reason}"),
                    _ => "kept".to_string(),
                };
                format!(
                    "{}  {}  {}  {}",
                    item.branch.as_deref().unwrap_or("(detached)"),
                    size_of(item),
                    state,
                    item.path
                )
            })
            .collect(),
    );
    section(
        format!("NOT MERGED ({})", unmerged.len()),
        unmerged
            .iter()
            .map(|item| {
                let ahead = item.ahead.map_or_else(
                    || "commits unknown".to_string(),
                    |count| plural(count as usize, "commit ahead", "commits ahead"),
                );
                let last = item
                    .last_commit
                    .as_deref()
                    .map(|date| format!(", last {}", date.get(..10).unwrap_or(date)))
                    .unwrap_or_default();
                let dirty = match item.dirty {
                    Some(0) | None => String::new(),
                    Some(count) => format!(", {count} uncommitted"),
                };
                format!(
                    "{}  {}  {ahead}{last}{dirty}  {}",
                    item.branch.as_deref().unwrap_or("(detached)"),
                    size_of(item),
                    item.path
                )
            })
            .collect(),
    );
    section(
        format!("ORPHANS: folder gone ({})", orphans.len()),
        orphans
            .iter()
            .map(|item| {
                format!(
                    "{}  {}  {}",
                    item.branch.as_deref().unwrap_or("(detached)"),
                    if item.safe {
                        "safe to clean"
                    } else {
                        "kept: locked"
                    },
                    item.path
                )
            })
            .collect(),
    );

    let safe: Vec<&Item> = merged
        .iter()
        .chain(&orphans)
        .filter(|item| item.safe)
        .collect();
    out.push(String::new());
    out.push(if safe.is_empty() {
        "Nothing is safe to clean.".to_string()
    } else {
        format!(
            "{} safe to clean ({}): teskad worktrees clean",
            plural(safe.len(), "worktree", "worktrees"),
            total(&safe)
        )
    });
    out.join("\n")
}

// ---------------------------------------------------------------------------
// The cleanup
// ---------------------------------------------------------------------------

fn clean_command(args: &Args, clean: &CleanArgs) -> ExitCode {
    let backend = match Running::connect(args.workspace.as_deref()) {
        Ok(backend) => backend,
        Err(message) => {
            eprintln!("teskad: {message}");
            return ExitCode::FAILURE;
        }
    };
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let mut out = std::io::stdout().lock();
    match clean_flow(&backend, clean, &mut stdin.lock(), &mut out, interactive) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            eprintln!("teskad: {message}");
            ExitCode::FAILURE
        }
    }
}

/// The whole of `clean`. `Ok(false)`: it ran, and something could not be
/// removed. `interactive`: a person can answer (stdin is a terminal).
fn clean_flow(
    backend: &dyn Backend,
    args: &CleanArgs,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    interactive: bool,
) -> Result<bool, String> {
    // Before anything is touched: an unmerged worktree is never removed
    // without someone there to read what is lost and say so.
    if args.include_unmerged && !interactive {
        return Err(
            "--include-unmerged needs a terminal to ask on: nothing was removed. \
             Unmerged worktrees lose commits, and only a person who reads them removes one."
                .into(),
        );
    }
    let say = |out: &mut dyn Write, text: &str| {
        // A closed pipe is not worth a panic.
        let _ = writeln!(out, "{text}");
    };

    let overview = backend.list()?;
    let merged = items(&overview, "merged");
    let orphans = items(&overview, "orphans");
    let unmerged = items(&overview, "unmerged");
    let mut all_well = true;

    for kept in merged.iter().filter(|item| !item.safe) {
        say(
            out,
            &format!(
                "Kept {}: {}",
                kept.branch.as_deref().unwrap_or(&kept.path),
                kept.reason.as_deref().unwrap_or("not safe to remove")
            ),
        );
    }
    let safe: Vec<&Item> = merged
        .iter()
        .chain(&orphans)
        .filter(|item| item.safe)
        .collect();
    if safe.is_empty() {
        say(out, "Nothing is safe to clean.");
    } else {
        say(
            out,
            &format!(
                "Safe to remove ({}, {}):",
                plural(safe.len(), "worktree", "worktrees"),
                total(&safe)
            ),
        );
        for item in &safe {
            say(
                out,
                &format!(
                    "  {}  {}  {}",
                    item.branch.as_deref().unwrap_or("(orphan)"),
                    size_of(item),
                    item.path
                ),
            );
        }
        let go = args.yes
            || ask(
                out,
                input,
                &format!(
                    "Remove {} ({})? [y/N] ",
                    plural(safe.len(), "worktree", "worktrees"),
                    total(&safe)
                ),
            )
            .is_some_and(|line| matches!(line.to_lowercase().as_str(), "y" | "yes"));
        if go {
            let ids: Vec<String> = safe.iter().map(|item| item.id.clone()).collect();
            let report = backend.clean(&ids)?;
            all_well &= print_report(out, &report);
        } else {
            say(out, "Nothing removed.");
        }
    }

    if args.include_unmerged {
        if args.yes {
            say(
                out,
                "--yes does not apply to unmerged worktrees: each one asks.",
            );
        }
        all_well &= unmerged_flow(backend, &unmerged, input, out);
    }
    Ok(all_well)
}

fn print_report(out: &mut dyn Write, report: &Value) -> bool {
    let mut well = true;
    for removed in report["removed"].as_array().into_iter().flatten() {
        let branch = match (
            removed["branch"].as_str(),
            removed["branchDeleted"].as_bool(),
        ) {
            (Some(name), Some(true)) => format!(", branch {name} deleted"),
            (Some(name), _) => format!(", branch {name} kept"),
            _ => String::new(),
        };
        let _ = writeln!(
            out,
            "Removed {}{branch}",
            removed["path"].as_str().unwrap_or("?")
        );
    }
    let pruned = report["pruned"].as_array().map_or(0, Vec::len);
    if pruned > 0 {
        let _ = writeln!(
            out,
            "Pruned {}",
            plural(pruned, "orphan worktree", "orphan worktrees")
        );
    }
    for (key, label) in [("refused", "Refused"), ("failed", "Failed")] {
        for entry in report[key].as_array().into_iter().flatten() {
            well &= key == "refused";
            let _ = writeln!(
                out,
                "{label} {}: {}",
                entry["id"].as_str().unwrap_or("?"),
                entry["reason"].as_str().unwrap_or("")
            );
        }
    }
    well
}

/// Each unmerged worktree, with what would be lost, and the word `delete`
/// typed for it. Anything else keeps it.
fn unmerged_flow(
    backend: &dyn Backend,
    unmerged: &[Item],
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> bool {
    if unmerged.is_empty() {
        let _ = writeln!(out, "No unmerged worktree.");
        return true;
    }
    let mut well = true;
    for item in unmerged {
        let name = item.branch.as_deref().unwrap_or("(detached)");
        let _ = writeln!(out);
        let _ = writeln!(out, "Not merged: {name}  {}", item.path);
        let lost = item.ahead.map_or_else(
            || "an unknown number of commits".to_string(),
            |count| plural(count as usize, "commit", "commits"),
        );
        let _ = writeln!(out, "  {lost} not on the main checkout will be lost:");
        for line in &item.commits {
            let _ = writeln!(out, "    {line}");
        }
        let hidden = (item.ahead.unwrap_or(0) as usize).saturating_sub(item.commits.len());
        if hidden > 0 {
            let _ = writeln!(out, "    …and {hidden} more");
        }
        if let Some(count) = item.dirty.filter(|count| *count > 0) {
            let _ = writeln!(
                out,
                "  {} will be lost too.",
                plural(count as usize, "uncommitted file", "uncommitted files")
            );
        }
        if item.held {
            let _ = writeln!(out, "  Skipped: a pane is open in it. Close it first.");
            continue;
        }
        if item.locked {
            let _ = writeln!(out, "  Skipped: it is locked. Unlock it first.");
            continue;
        }
        let Some(head) = item.head.as_deref() else {
            let _ = writeln!(out, "  Skipped: its head is unknown.");
            continue;
        };
        let typed = ask(
            out,
            input,
            "  Delete it, and these commits, for good? Type \"delete\" to confirm, anything else keeps it: ",
        );
        if typed.as_deref() != Some("delete") {
            let _ = writeln!(out, "  Kept.");
            continue;
        }
        match backend.remove_unmerged(&item.id, head) {
            Ok(removed) => {
                let branch = match removed["branchDeleted"].as_bool() {
                    Some(true) => ", branch deleted",
                    _ => ", branch kept",
                };
                let _ = writeln!(out, "  Removed {}{branch}", item.path);
            }
            Err(error) => {
                well = false;
                let _ = writeln!(out, "  Not removed: {error}");
            }
        }
    }
    well
}

/// Writes `question`, reads one line. `None` when there is nothing to read:
/// closed input answers no.
fn ask(out: &mut dyn Write, input: &mut dyn BufRead, question: &str) -> Option<String> {
    let _ = write!(out, "{question}");
    let _ = out.flush();
    let mut line = String::new();
    match input.read_line(&mut line) {
        Ok(0) | Err(_) => {
            let _ = writeln!(out);
            None
        }
        Ok(_) => Some(line.trim().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[derive(Default)]
    struct Fake {
        overview: Value,
        cleaned: RefCell<Vec<Vec<String>>>,
        lost: RefCell<Vec<(String, String)>>,
    }

    impl Backend for Fake {
        fn list(&self) -> Result<Value, String> {
            Ok(self.overview.clone())
        }
        fn clean(&self, ids: &[String]) -> Result<Value, String> {
            self.cleaned.borrow_mut().push(ids.to_vec());
            Ok(json!({
                "removed": [{ "path": ids[0], "branch": "done", "branchDeleted": true }],
                "pruned": [], "refused": [], "failed": []
            }))
        }
        fn remove_unmerged(&self, id: &str, head: &str) -> Result<Value, String> {
            self.lost.borrow_mut().push((id.into(), head.into()));
            Ok(json!({ "path": id, "branchDeleted": true }))
        }
    }

    fn fake() -> Fake {
        Fake {
            overview: json!({
                "target": "main",
                "merged": [
                    { "id": "/wt/done", "path": "/wt/done", "branch": "done", "safe": true,
                      "sizeBytes": 1288490188u64 },
                    { "id": "/wt/dirty", "path": "/wt/dirty", "branch": "dirty", "safe": false,
                      "reason": "it has 2 uncommitted files", "sizeBytes": 10 }
                ],
                "unmerged": [
                    { "id": "/wt/a", "path": "/wt/a", "branch": "a", "safe": false, "ahead": 3,
                      "commits": ["c3 third", "c2 second"], "head": "H-A", "dirty": 1,
                      "lastCommit": "2026-12-01T10:00:00+01:00", "sizeBytes": 5 },
                    { "id": "/wt/b", "path": "/wt/b", "branch": "b", "safe": false, "ahead": 1,
                      "commits": ["b1 only"], "head": "H-B", "sizeBytes": 5 }
                ],
                "orphans": []
            }),
            ..Fake::default()
        }
    }

    fn flow(
        backend: &Fake,
        yes: bool,
        include_unmerged: bool,
        typed: &str,
        interactive: bool,
    ) -> (Result<bool, String>, String) {
        let mut out = Vec::new();
        let result = clean_flow(
            backend,
            &CleanArgs {
                yes,
                include_unmerged,
            },
            &mut typed.as_bytes(),
            &mut out,
            interactive,
        );
        (result, String::from_utf8(out).unwrap())
    }

    #[test]
    fn sizes_read_in_the_unit_that_fits() {
        assert_eq!(human(0), "0 B");
        assert_eq!(human(2048), "2.0 KB");
        assert_eq!(human(1288490188), "1.2 GB");
        assert_eq!(human(300 * 1024 * 1024), "300 MB");
    }

    #[test]
    fn the_listing_shows_the_groups_the_reasons_and_what_is_safe() {
        let text = table(&fake().overview);
        assert!(text.contains("MERGED into main (2)"), "{text}");
        assert!(
            text.contains("done  1.2 GB  safe to clean  /wt/done"),
            "{text}"
        );
        assert!(text.contains("kept: it has 2 uncommitted files"), "{text}");
        assert!(text.contains("NOT MERGED (2)"), "{text}");
        assert!(
            text.contains("3 commits ahead, last 2026-12-01, 1 uncommitted"),
            "{text}"
        );
        assert!(
            text.contains("1 worktree safe to clean (1.2 GB): teskad worktrees clean"),
            "{text}"
        );
        assert_eq!(
            table(&json!({ "merged": [], "unmerged": [], "orphans": [] })),
            "No worktree besides the main checkout."
        );
    }

    #[test]
    fn a_plain_clean_asks_and_removes_the_safe_ones_only_on_yes() {
        let backend = fake();
        let (result, text) = flow(&backend, false, false, "y\n", true);
        assert_eq!(result, Ok(true));
        assert!(text.contains("Remove 1 worktree (1.2 GB)? [y/N]"), "{text}");
        assert_eq!(*backend.cleaned.borrow(), [vec!["/wt/done".to_string()]]);
        assert!(backend.lost.borrow().is_empty());

        for answer in ["\n", "n\n", "no\n", ""] {
            let backend = fake();
            let (_, text) = flow(&backend, false, false, answer, true);
            assert!(backend.cleaned.borrow().is_empty(), "{answer:?}");
            assert!(text.contains("Nothing removed."), "{text}");
        }
    }

    #[test]
    fn yes_skips_the_question_but_never_reaches_an_unmerged_worktree() {
        let backend = fake();
        let (result, text) = flow(&backend, true, false, "", false);
        assert_eq!(result, Ok(true));
        assert_eq!(backend.cleaned.borrow().len(), 1);
        assert!(!text.contains("[y/N]"));
        assert!(backend.lost.borrow().is_empty());

        // With --include-unmerged, --yes still leaves each to its own answer:
        // nobody types « delete », so nothing of theirs goes.
        let backend = fake();
        let (_, text) = flow(&backend, true, true, "\ny\nyes\n", true);
        assert!(backend.lost.borrow().is_empty(), "{text}");
        assert!(
            text.contains("--yes does not apply to unmerged worktrees"),
            "{text}"
        );
    }

    #[test]
    fn an_unmerged_worktree_shows_what_is_lost_and_goes_on_the_word_delete() {
        let backend = fake();
        let (result, text) = flow(&backend, true, true, "delete\nkeep it\n", true);
        assert_eq!(result, Ok(true));
        assert!(
            text.contains("3 commits not on the main checkout will be lost:"),
            "{text}"
        );
        assert!(text.contains("c3 third"), "{text}");
        assert!(text.contains("…and 1 more"), "{text}");
        assert!(
            text.contains("1 uncommitted file will be lost too."),
            "{text}"
        );
        assert_eq!(
            *backend.lost.borrow(),
            [("/wt/a".to_string(), "H-A".to_string())]
        );
        assert!(text.contains("Kept."), "{text}");
    }

    #[test]
    fn without_a_terminal_nothing_is_removed_when_unmerged_ones_are_asked_for() {
        let backend = fake();
        let (result, _) = flow(&backend, true, true, "delete\ndelete\n", false);
        assert!(result.unwrap_err().contains("needs a terminal"));
        assert!(backend.cleaned.borrow().is_empty());
        assert!(backend.lost.borrow().is_empty());
    }

    #[test]
    fn a_closed_input_answers_no() {
        let backend = fake();
        let (_, _) = flow(&backend, false, true, "", true);
        assert!(backend.cleaned.borrow().is_empty());
        assert!(backend.lost.borrow().is_empty());
    }

    #[test]
    fn a_held_or_locked_unmerged_worktree_is_skipped_without_asking() {
        let mut backend = fake();
        backend.overview["unmerged"][0]["held"] = json!(true);
        backend.overview["unmerged"][1]["locked"] = json!("");
        let (_, text) = flow(&backend, false, true, "n\ndelete\ndelete\n", true);
        assert!(backend.lost.borrow().is_empty(), "{text}");
        assert!(text.contains("a pane is open in it"), "{text}");
        assert!(text.contains("it is locked"), "{text}");
    }
}
