//! Which worktrees of a workspace can go, and the removal of the ones that
//! can go without risk.
//!
//! The panel's « Clean up merged… », the orchestrator's `worktree_*` tools,
//! the reminder in Orchestration and `teskad worktrees` all answer the same
//! question, and they answer it with [`safe_to_clean`]: a merged branch with
//! a commit of its own, nothing uncommitted, no lock, no pane in it. There is
//! no second copy of that rule.
//!
//! Three groups, as the person thinks of them:
//! - **merged**: the branch is on the main checkout's HEAD. Safe when the rule
//!   says so; the others are listed with the reason they stay.
//! - **unmerged**: commits the main checkout does not have. Never safe. Only
//!   the person removes one, from the command line, after reading what is lost
//!   ([`remove_unmerged`]).
//! - **orphans**: git lists them but their folder is gone (`prunable`). Pruning
//!   them loses nothing.
//!
//! Nothing here runs by itself. Every removal is a call somebody made: the
//! person (panel, CLI) or the orchestrator (`worktree_cleanup`).
//!
//! Sizes: walking a `node_modules` takes seconds, so a size is measured on a
//! thread of its own and kept for [`SIZE_TTL`]. A survey never waits for it;
//! an entry whose size is not known yet says so (`size_pending`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::git::{self, MergedWorktree, Worktree};

/// The commits listed for an unmerged worktree: enough to recognise the work.
const COMMITS_SHOWN: usize = 20;

/// How long a measured size is kept. Short: a worker builds in its worktree.
pub const SIZE_TTL: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// The rule
// ---------------------------------------------------------------------------

/// What keeps a merged worktree from being removed without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocker {
    Locked,
    Dirty(u32),
    /// git could not say: never taken for clean.
    DirtyUnknown,
    /// Its head is the main checkout's: a worker that has just started looks
    /// exactly like a finished one.
    NoOwnCommit,
    /// A pane of Teskad runs in it, or under it.
    Held,
}

impl Blocker {
    pub fn describe(self) -> String {
        match self {
            Blocker::Locked => "it is locked".into(),
            Blocker::Dirty(1) => "it has 1 uncommitted file".into(),
            Blocker::Dirty(count) => format!("it has {count} uncommitted files"),
            Blocker::DirtyUnknown => "git could not tell whether it has uncommitted changes".into(),
            Blocker::NoOwnCommit => {
                "its branch has no commit of its own (a worker may be starting)".into()
            }
            Blocker::Held => "a pane is open in it".into(),
        }
    }
}

/// The first thing that keeps `item` — already known to be on a merged
/// branch — from being removed without asking, if there is one.
pub fn blocker(item: &MergedWorktree) -> Option<Blocker> {
    if item.locked.is_some() {
        Some(Blocker::Locked)
    } else if item.held {
        Some(Blocker::Held)
    } else {
        match item.dirty {
            Some(0) => item.no_own_commit.then_some(Blocker::NoOwnCommit),
            Some(count) => Some(Blocker::Dirty(count)),
            None => Some(Blocker::DirtyUnknown),
        }
    }
}

/// THE rule: merged, nothing uncommitted, unlocked, at least one commit of its
/// own, no pane open in it. What the panel ticks by default, what the
/// orchestrator may remove alone, what the command line removes on a plain
/// « yes ».
pub fn safe_to_clean(item: &MergedWorktree) -> bool {
    blocker(item).is_none()
}

// ---------------------------------------------------------------------------
// The survey
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Group {
    Merged,
    Unmerged,
    Orphan,
}

/// One worktree, as `worktree_list`, the CLI and the reminder show it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// What `worktree_cleanup` takes: the worktree's path.
    pub id: String,
    pub path: String,
    pub branch: Option<String>,
    pub group: Group,
    /// Can go without risk: [`safe_to_clean`] for a merged one, nothing to
    /// lose for an orphan, never for an unmerged one.
    pub safe: bool,
    /// Why it stays, when it is not safe.
    pub reason: Option<String>,
    pub locked: Option<String>,
    /// Uncommitted files; `None` when git could not say. Not read for orphans.
    pub dirty: Option<u32>,
    pub held: bool,
    /// Unmerged: commits the main checkout does not have.
    pub ahead: Option<u32>,
    /// Unmerged: the commits, newest first (`<short sha> <subject>`), at most 20.
    pub commits: Vec<String>,
    /// Unmerged: the head commit, to confirm what was read is what is removed.
    pub head: Option<String>,
    /// Date of the last commit, ISO 8601.
    pub last_commit: Option<String>,
    pub size_bytes: Option<u64>,
    /// The size is being measured: ask again in a moment.
    pub size_pending: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    /// The branch the unmerged commits are counted against.
    pub target: Option<String>,
    pub merged: Vec<Entry>,
    pub unmerged: Vec<Entry>,
    pub orphans: Vec<Entry>,
}

impl Overview {
    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.merged
            .iter()
            .chain(&self.unmerged)
            .chain(&self.orphans)
    }

    /// What the orchestrator or a plain « yes » may remove: safe merged
    /// worktrees and orphans.
    pub fn cleanable(&self) -> impl Iterator<Item = &Entry> {
        self.merged
            .iter()
            .chain(&self.orphans)
            .filter(|entry| entry.safe)
    }

    pub fn cleanable_count(&self) -> usize {
        self.cleanable().count()
    }

    /// Size of what [`cleanable`](Self::cleanable) holds, as far as it is
    /// measured, and whether some of it is not yet.
    pub fn cleanable_size(&self) -> (u64, bool) {
        let mut total = 0;
        let mut pending = false;
        for entry in self.cleanable() {
            match entry.size_bytes {
                Some(bytes) => total += bytes,
                None => pending |= entry.size_pending,
            }
        }
        (total, pending)
    }

    fn sized(&mut self, sizes: &'static SizeCache) {
        for entry in self
            .merged
            .iter_mut()
            .chain(&mut self.unmerged)
            .chain(&mut self.orphans)
        {
            // An orphan has no folder: nothing to measure.
            if entry.group == Group::Orphan {
                entry.size_bytes = Some(0);
                continue;
            }
            match sizes.get(&entry.path) {
                Some(bytes) => entry.size_bytes = Some(bytes),
                None => entry.size_pending = true,
            }
        }
    }
}

/// The survey of the repository holding `dir`: `held` are the folders panes
/// run in, a pane in a subfolder counting. Sizes come from the shared cache;
/// the ones not measured yet are started and reported pending.
pub fn survey(dir: &Path, held: &[String]) -> Result<Overview, String> {
    let mut overview = survey_with(dir, held)?;
    overview.sized(SizeCache::shared());
    Ok(overview)
}

/// [`survey`], then waits at most `wait` for the sizes still being measured.
/// For callers that are not a loop of anybody's (the command line).
pub fn survey_waiting(dir: &Path, held: &[String], wait: Duration) -> Result<Overview, String> {
    let deadline = Instant::now() + wait;
    loop {
        let overview = survey(dir, held)?;
        let pending = overview.entries().any(|entry| entry.size_pending);
        if !pending || Instant::now() >= deadline {
            return Ok(overview);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn survey_with(dir: &Path, held: &[String]) -> Result<Overview, String> {
    let listed = git::worktrees_of(dir)?;
    let Some(main) = listed.iter().find(|entry| entry.is_main && !entry.bare) else {
        return Ok(Overview::default());
    };
    let main_path = PathBuf::from(&main.path);
    let main_head = main.head.clone();
    let target = main.branch.clone();

    let mut overview = Overview {
        target,
        ..Overview::default()
    };

    let merged = git::merged_of(dir, held)?;
    let merged_paths: HashSet<String> = merged
        .iter()
        .map(|item| git::compare_key(&item.path))
        .collect();
    for item in &merged {
        let blocked = blocker(item);
        overview.merged.push(Entry {
            id: item.path.clone(),
            path: item.path.clone(),
            branch: Some(item.branch.clone()),
            group: Group::Merged,
            safe: blocked.is_none(),
            reason: blocked.map(Blocker::describe),
            locked: item.locked.clone(),
            dirty: item.dirty,
            held: item.held,
            ahead: None,
            commits: Vec::new(),
            head: None,
            last_commit: last_commit(&main_path, listed_head(&listed, &item.path)),
            size_bytes: None,
            size_pending: false,
        });
    }

    for worktree in &listed {
        if worktree.is_main || worktree.bare {
            continue;
        }
        if worktree.prunable.is_some() {
            overview.orphans.push(orphan(worktree));
            continue;
        }
        if worktree.is_current || merged_paths.contains(&git::compare_key(&worktree.path)) {
            continue;
        }
        overview
            .unmerged
            .push(unmerged(&main_path, main_head.as_deref(), worktree, held));
    }
    Ok(overview)
}

fn listed_head<'a>(listed: &'a [Worktree], path: &str) -> Option<&'a str> {
    let key = git::compare_key(path);
    listed
        .iter()
        .find(|entry| git::compare_key(&entry.path) == key)
        .and_then(|entry| entry.head.as_deref())
}

fn last_commit(repo: &Path, head: Option<&str>) -> Option<String> {
    let head = head?;
    let out = git::git_text(repo, &["log", "-1", "--format=%cI", head]).ok()?;
    let date = out.trim();
    (!date.is_empty()).then(|| date.to_string())
}

fn orphan(worktree: &Worktree) -> Entry {
    let locked = worktree.locked.is_some();
    Entry {
        id: worktree.path.clone(),
        path: worktree.path.clone(),
        branch: worktree.branch.clone(),
        group: Group::Orphan,
        // `git worktree prune` skips a locked one.
        safe: !locked,
        reason: locked.then(|| Blocker::Locked.describe()),
        locked: worktree.locked.clone(),
        dirty: None,
        held: false,
        ahead: None,
        commits: Vec::new(),
        head: None,
        last_commit: None,
        size_bytes: None,
        size_pending: false,
    }
}

fn unmerged(main: &Path, main_head: Option<&str>, worktree: &Worktree, held: &[String]) -> Entry {
    let head = worktree.head.clone();
    let range = match (main_head, head.as_deref()) {
        (Some(base), Some(head)) => Some(format!("{base}..{head}")),
        _ => None,
    };
    let ahead = range.as_deref().and_then(|range| {
        git::git_text(main, &["rev-list", "--count", range])
            .ok()
            .and_then(|out| out.trim().parse().ok())
    });
    let commits = range
        .as_deref()
        .and_then(|range| {
            let limit = format!("-{COMMITS_SHOWN}");
            git::git_text(main, &["log", &limit, "--format=%h %s", range]).ok()
        })
        .map(|out| out.lines().map(str::to_string).collect())
        .unwrap_or_default();
    let held = git::is_held(held, &worktree.path);
    Entry {
        id: worktree.path.clone(),
        path: worktree.path.clone(),
        branch: worktree.branch.clone(),
        group: Group::Unmerged,
        safe: false,
        reason: Some("its commits are not on the main checkout: only the person removes it".into()),
        locked: worktree.locked.clone(),
        dirty: git::dirty_files(&worktree.path),
        held,
        ahead,
        commits,
        head: head.clone(),
        last_commit: last_commit(main, head.as_deref()),
        size_bytes: None,
        size_pending: false,
    }
}

// ---------------------------------------------------------------------------
// Sizes
// ---------------------------------------------------------------------------

/// Sizes of folders, measured off the caller's thread and kept for a while.
pub struct SizeCache {
    inner: Mutex<Sizes>,
    ttl: Duration,
}

#[derive(Default)]
struct Sizes {
    known: HashMap<String, (Instant, u64)>,
    measuring: HashSet<String>,
}

impl SizeCache {
    pub fn new(ttl: Duration) -> &'static SizeCache {
        Box::leak(Box::new(SizeCache {
            inner: Mutex::new(Sizes::default()),
            ttl,
        }))
    }

    /// The one every survey shares.
    pub fn shared() -> &'static SizeCache {
        static SHARED: OnceLock<&'static SizeCache> = OnceLock::new();
        SHARED.get_or_init(|| SizeCache::new(SIZE_TTL))
    }

    /// The size of `folder` if it was measured less than the TTL ago. If not,
    /// a measure is started on a thread of its own (one at a time per folder)
    /// and the answer is `None`: never a wait.
    pub fn get(&'static self, folder: &str) -> Option<u64> {
        let key = git::compare_key(folder);
        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((when, bytes)) = inner.known.get(&key) {
                if when.elapsed() < self.ttl {
                    return Some(*bytes);
                }
            }
            if !inner.measuring.insert(key.clone()) {
                return None;
            }
        }
        let path = folder.to_string();
        let spawned = std::thread::Builder::new()
            .name("worktree-size".into())
            .spawn(move || {
                let bytes = tree_size(Path::new(&path));
                let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                inner.measuring.remove(&key);
                inner.known.insert(key, (Instant::now(), bytes));
            });
        if spawned.is_err() {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            inner.measuring.remove(&git::compare_key(folder));
        }
        None
    }

    /// Forgets a folder that was removed.
    fn forget(&self, folder: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.known.remove(&git::compare_key(folder));
    }
}

/// Bytes of the files under `root`; a link counts for itself and is never
/// entered, so a junction in `node_modules` does not count its target.
pub fn tree_size(root: &Path) -> u64 {
    let mut total = 0;
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() {
                pending.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}

// ---------------------------------------------------------------------------
// The removals
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Removed {
    pub path: String,
    pub branch: Option<String>,
    pub branch_deleted: bool,
    /// Why the branch stays, when it does.
    pub branch_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Refused {
    pub id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Cleaned {
    pub removed: Vec<Removed>,
    /// Orphans `git worktree prune` forgot.
    pub pruned: Vec<String>,
    /// Asked for, and not removed: the person decides.
    pub refused: Vec<Refused>,
    /// Safe, tried, and git or the disk said no.
    pub failed: Vec<Refused>,
}

/// The reason to give for an id that is not on the list of what may go.
const ASK_THE_PERSON: &str = "ask the person";

/// Removes what [`safe_to_clean`] allows, and prunes the orphans. `ids`
/// (paths, or branch names) narrows it; one that is not safe, or not a
/// worktree at all, is refused with its reason and nothing else changes for it.
///
/// The rule is read again here, against the repository as it is now: what a
/// caller listed a minute ago decides nothing. The worktree goes without
/// `--force`, so git itself refuses one that changed in between; its branch
/// goes with `-d`, which refuses one that is not merged.
pub fn clean_safe(dir: &Path, held: &[String], ids: Option<&[String]>) -> Result<Cleaned, String> {
    let overview = survey_with(dir, held)?;
    let main = main_checkout(dir)?;
    let mut out = Cleaned::default();

    // What was asked for, and what is on the list.
    let wanted: Option<Vec<&String>> = ids.map(|ids| ids.iter().collect());
    let is_wanted = |entry: &Entry| match &wanted {
        None => true,
        Some(ids) => ids.iter().any(|id| names(entry, id)),
    };
    if let Some(ids) = ids {
        for id in ids {
            match overview.entries().find(|entry| names(entry, id)) {
                None => out.refused.push(Refused {
                    id: id.clone(),
                    reason: format!("no such worktree in this workspace: {ASK_THE_PERSON}"),
                }),
                Some(entry) if !entry.safe => out.refused.push(Refused {
                    id: id.clone(),
                    reason: format!(
                        "{}: {ASK_THE_PERSON}",
                        entry
                            .reason
                            .as_deref()
                            .unwrap_or("it is not safe to remove")
                    ),
                }),
                Some(_) => {}
            }
        }
    }

    for entry in overview
        .merged
        .iter()
        .filter(|entry| entry.safe && is_wanted(entry))
    {
        let main = main.to_string_lossy();
        match git::remove_worktree(&main, &entry.path, false, None, git::HOOK_TIMEOUT) {
            Ok(result) if result.removed => {
                SizeCache::shared().forget(&entry.path);
                out.removed.push(delete_merged_branch(&main, entry));
            }
            Ok(result) => out.failed.push(Refused {
                id: entry.id.clone(),
                reason: result
                    .message
                    .unwrap_or_else(|| "git refused to remove it".into()),
            }),
            Err(error) => out.failed.push(Refused {
                id: entry.id.clone(),
                reason: error,
            }),
        }
    }

    let orphans: Vec<&Entry> = overview
        .orphans
        .iter()
        .filter(|entry| entry.safe && is_wanted(entry))
        .collect();
    // `git worktree prune` forgets every orphan at once and cannot be aimed.
    // Naming only some of them would prune the others too: refused.
    let all_orphans = overview.orphans.iter().filter(|entry| entry.safe).count();
    let prune = if ids.is_some() && !orphans.is_empty() && orphans.len() < all_orphans {
        for entry in &orphans {
            out.refused.push(Refused {
                id: entry.id.clone(),
                reason: "git prunes all orphans together, so it cannot forget only some: \
                         call again without ids"
                    .into(),
            });
        }
        false
    } else {
        !orphans.is_empty()
    };
    if prune {
        match git::git_text(&main, &["worktree", "prune"]) {
            Ok(_) => {
                git::forget_shared_roots();
                out.pruned = orphans.iter().map(|entry| entry.path.clone()).collect();
            }
            Err(error) => out.failed.push(Refused {
                id: "orphans".into(),
                reason: error,
            }),
        }
    }
    Ok(out)
}

/// An id is a worktree's path, or its branch.
fn names(entry: &Entry, id: &str) -> bool {
    git::compare_key(&entry.path) == git::compare_key(id) || entry.branch.as_deref() == Some(id)
}

fn main_checkout(dir: &Path) -> Result<PathBuf, String> {
    git::worktrees_of(dir)?
        .into_iter()
        .find(|entry| entry.is_main && !entry.bare)
        .map(|entry| PathBuf::from(entry.path))
        .ok_or_else(|| "this repository has no main checkout".to_string())
}

/// `branch -d`: git deletes it only if it is merged. A refusal is a note, not
/// a failure: the worktree is gone either way.
fn delete_merged_branch(main: &str, entry: &Entry) -> Removed {
    let branch = entry.branch.clone();
    let (deleted, note) = match &branch {
        Some(name) => match git::git_text(Path::new(main), &["branch", "-d", name]) {
            Ok(_) => (true, None),
            Err(error) => (false, Some(error)),
        },
        None => (false, None),
    };
    Removed {
        path: entry.path.clone(),
        branch,
        branch_deleted: deleted,
        branch_note: note,
    }
}

/// Removes an unmerged worktree and its branch, for good: the commits only it
/// had are gone. This is the person's call and no one else's: the server hands
/// it to the command line alone, and it wants the head the person was shown
/// (`confirmed_head`), so that what is lost is what was listed. A pane in it,
/// a lock, or a head that moved since refuse it.
pub fn remove_unmerged(
    dir: &Path,
    held: &[String],
    id: &str,
    confirmed_head: &str,
) -> Result<Removed, String> {
    let overview = survey_with(dir, held)?;
    let main = main_checkout(dir)?;
    let entry = overview
        .unmerged
        .iter()
        .find(|entry| names(entry, id))
        .ok_or_else(|| format!("{id} is not an unmerged worktree of this workspace"))?;
    if entry.head.as_deref() != Some(confirmed_head) {
        return Err(format!(
            "{} changed since it was listed: look at it again before removing it",
            entry.path
        ));
    }
    if entry.held {
        return Err(format!("a pane is open in {}: close it first", entry.path));
    }
    if entry.locked.is_some() {
        return Err(format!("{} is locked: unlock it first", entry.path));
    }
    let main = main.to_string_lossy().into_owned();
    match git::remove_worktree(&main, &entry.path, true, None, git::HOOK_TIMEOUT) {
        Ok(result) if result.removed => {}
        Ok(result) => {
            return Err(result
                .message
                .unwrap_or_else(|| "git refused to remove it".into()))
        }
        Err(error) => return Err(error),
    }
    SizeCache::shared().forget(&entry.path);
    let branch = entry.branch.clone();
    let (deleted, note) = match &branch {
        Some(name) => match git::git_text(Path::new(&main), &["branch", "-D", name]) {
            Ok(_) => (true, None),
            Err(error) => (false, Some(error)),
        },
        None => (false, None),
    };
    Ok(Removed {
        path: entry.path.clone(),
        branch,
        branch_deleted: deleted,
        branch_note: note,
    })
}

#[cfg(test)]
pub(crate) mod tests;
