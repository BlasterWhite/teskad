use std::path::{Path, PathBuf};
use std::process::Command;

use super::*;

pub(crate) fn git(dir: &Path, args: &[&str]) -> bool {
    let empty = dir.join(".fixture-gitconfig");
    let _ = std::fs::write(&empty, "");
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", &empty)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

pub(crate) fn write(root: &Path, relative: &str, body: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parents");
    }
    std::fs::write(path, body).expect("write");
}

/// A repository on `main` with one commit; `None` where git is missing.
pub(crate) fn repo(tag: &str) -> Option<PathBuf> {
    let dir = crate::testdir::scratch(&format!("sweep-{tag}"));
    if !git(&dir, &["init", "-q"]) {
        return None;
    }
    std::fs::write(dir.join(".git/info/exclude"), ".fixture-gitconfig\n").expect("exclude");
    assert!(git(&dir, &["symbolic-ref", "HEAD", "refs/heads/main"]));
    write(&dir, "README.md", "hello\n");
    assert!(git(&dir, &["add", "."]));
    assert!(git(&dir, &["commit", "-q", "-m", "init"]));
    Some(dir)
}

/// A linked worktree on a new branch; `commit` gives it one commit of its own.
pub(crate) fn worktree(main: &Path, branch: &str, commit: bool) -> PathBuf {
    let target = crate::testdir::scratch(&format!("sweep-wt-{branch}")).join("wt");
    let arg = target.to_string_lossy().into_owned();
    assert!(git(main, &["worktree", "add", "-q", "-b", branch, &arg]));
    if commit {
        write(&target, &format!("src/{branch}.txt"), "work\n");
        assert!(git(&target, &["add", "."]));
        assert!(git(
            &target,
            &["commit", "-q", "-m", &format!("work on {branch}")]
        ));
    }
    target
}

/// What a delivery does: a merge commit, so main's head is not the branch's.
pub(crate) fn deliver(main: &Path, branch: &str) {
    write(main, &format!("main-{branch}.txt"), "main moved\n");
    assert!(git(main, &["add", "."]));
    assert!(git(
        main,
        &["commit", "-q", "-m", &format!("main moves before {branch}")]
    ));
    assert!(git(main, &["merge", "-q", "--no-ff", "-m", "land", branch]));
}

fn item() -> MergedWorktree {
    MergedWorktree {
        path: "/wt".into(),
        branch: "b".into(),
        locked: None,
        dirty: Some(0),
        no_own_commit: false,
        held: false,
        preselected: false,
    }
}

#[test]
fn the_rule_wants_clean_unlocked_unheld_and_a_commit_of_its_own() {
    assert!(safe_to_clean(&item()));
    let mut locked = item();
    locked.locked = Some(String::new());
    assert_eq!(blocker(&locked), Some(Blocker::Locked));
    let mut dirty = item();
    dirty.dirty = Some(2);
    assert_eq!(blocker(&dirty), Some(Blocker::Dirty(2)));
    let mut unknown = item();
    unknown.dirty = None;
    assert_eq!(blocker(&unknown), Some(Blocker::DirtyUnknown));
    let mut fresh = item();
    fresh.no_own_commit = true;
    assert_eq!(blocker(&fresh), Some(Blocker::NoOwnCommit));
    let mut held = item();
    held.held = true;
    assert_eq!(blocker(&held), Some(Blocker::Held));
}

#[test]
fn the_panel_s_tick_is_the_same_rule() {
    let Some(main) = repo("tick") else { return };
    let wt = worktree(&main, "done", true);
    deliver(&main, "done");
    let listed = git::merged_of(&main, &[]).expect("merged");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].preselected, safe_to_clean(&listed[0]));
    assert!(listed[0].preselected);
    // A pane in a subfolder holds it, for the panel as for the others.
    let held = [wt.join("src").to_string_lossy().into_owned()];
    let listed = git::merged_of(&main, &held).expect("merged");
    assert!(listed[0].held && !listed[0].preselected);
}

#[test]
fn a_survey_sorts_merged_unmerged_and_orphans() {
    let Some(main) = repo("groups") else { return };
    let _done = worktree(&main, "done", true);
    deliver(&main, "done");
    let _wip = worktree(&main, "wip", true);
    let gone = worktree(&main, "gone", true);
    std::fs::remove_dir_all(&gone).expect("folder removed");

    let overview = survey(&main, &[]).expect("survey");
    assert_eq!(overview.target.as_deref(), Some("main"));
    assert_eq!(overview.merged.len(), 1);
    assert_eq!(overview.merged[0].branch.as_deref(), Some("done"));
    assert!(overview.merged[0].safe);
    assert!(overview.merged[0].last_commit.is_some());

    assert_eq!(overview.unmerged.len(), 1);
    let wip = &overview.unmerged[0];
    assert_eq!(wip.branch.as_deref(), Some("wip"));
    assert!(!wip.safe);
    assert_eq!(wip.ahead, Some(1));
    assert_eq!(wip.commits.len(), 1);
    assert!(wip.commits[0].ends_with("work on wip"), "{:?}", wip.commits);
    assert!(wip.head.is_some() && wip.last_commit.is_some());

    assert_eq!(overview.orphans.len(), 1);
    assert!(overview.orphans[0].safe);
    assert_eq!(overview.cleanable_count(), 2);
}

#[test]
fn a_survey_does_not_wait_for_sizes_and_they_arrive() {
    let Some(main) = repo("sizes") else { return };
    let wt = worktree(&main, "done", true);
    write(&wt, "big.bin", &"x".repeat(5000));
    assert!(git(&wt, &["add", "."]));
    assert!(git(&wt, &["commit", "-q", "-m", "big"]));
    deliver(&main, "done");
    let first = survey(&main, &[]).expect("survey");
    // Either measured already (a very fast disk) or pending, never a wait.
    let entry = &first.merged[0];
    assert!(entry.size_bytes.is_some() || entry.size_pending);
    let later = survey_waiting(&main, &[], Duration::from_secs(10)).expect("survey");
    let size = later.merged[0].size_bytes.expect("measured");
    assert!(size >= 5000, "{size}");
    assert!(!later.merged[0].size_pending);
    let (total, pending) = later.cleanable_size();
    assert!(total >= 5000 && !pending);
}

#[test]
fn a_size_is_kept_for_the_ttl_then_measured_again() {
    let dir = crate::testdir::scratch("sweep-ttl");
    write(&dir, "a.txt", "1234");
    let cache = SizeCache::new(Duration::from_millis(150));
    let path = dir.to_string_lossy().into_owned();
    let wait = |cache: &'static SizeCache| {
        for _ in 0..200 {
            if let Some(bytes) = cache.get(&path) {
                return bytes;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("never measured");
    };
    assert_eq!(wait(cache), 4);
    write(&dir, "b.txt", "123456");
    assert_eq!(cache.get(&path), Some(4), "still the cached one");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(wait(cache), 10);
}

#[cfg(unix)]
#[test]
fn a_link_is_counted_for_itself_not_entered() {
    let dir = crate::testdir::scratch("sweep-link");
    let other = crate::testdir::scratch("sweep-link-target");
    write(&other, "huge.bin", &"x".repeat(100_000));
    write(&dir, "a.txt", "1234");
    std::os::unix::fs::symlink(&other, dir.join("link")).expect("link");
    assert!(tree_size(&dir) < 1000);
}

#[test]
fn cleaning_removes_the_safe_ones_their_merged_branch_and_the_orphans() {
    let Some(main) = repo("clean") else { return };
    let done = worktree(&main, "done", true);
    deliver(&main, "done");
    let wip = worktree(&main, "wip", true);
    let gone = worktree(&main, "gone", true);
    std::fs::remove_dir_all(&gone).expect("folder removed");

    let out = clean_safe(&main, &[], None).expect("clean");
    assert_eq!(out.removed.len(), 1);
    assert_eq!(out.removed[0].branch.as_deref(), Some("done"));
    assert!(out.removed[0].branch_deleted);
    assert_eq!(out.pruned.len(), 1);
    assert!(out.refused.is_empty() && out.failed.is_empty(), "{out:?}");
    assert!(!done.exists());
    assert!(wip.exists(), "the unmerged one is untouched");
    let branches = git::git_text(&main, &["branch", "--list"]).expect("branches");
    assert!(!branches.contains("done") && branches.contains("wip"));
    let left = survey(&main, &[]).expect("survey");
    assert!(left.merged.is_empty() && left.orphans.is_empty());
    assert_eq!(left.unmerged.len(), 1);
}

#[test]
fn cleaning_refuses_what_is_unmerged_dirty_locked_held_or_fresh() {
    let Some(main) = repo("refuse") else { return };
    let unmerged = worktree(&main, "unmerged", true);

    let dirty = worktree(&main, "dirty", true);
    deliver(&main, "dirty");
    write(&dirty, "scratch.txt", "not committed\n");

    let locked = worktree(&main, "locked", true);
    deliver(&main, "locked");
    assert!(git(&main, &["worktree", "lock", &locked.to_string_lossy()]));

    let held = worktree(&main, "held", true);
    deliver(&main, "held");

    // On main's head, with no commit of its own: a worker that just started.
    let fresh = worktree(&main, "fresh", false);

    let pane = [held.join("src").to_string_lossy().into_owned()];
    let ids: Vec<String> = ["unmerged", "dirty", "locked", "held", "fresh", "nope"]
        .iter()
        .map(|id| id.to_string())
        .collect();
    let out = clean_safe(&main, &pane, Some(&ids)).expect("clean");
    assert!(out.removed.is_empty(), "{out:?}");
    assert!(out.pruned.is_empty() && out.failed.is_empty());
    assert_eq!(out.refused.len(), 6);
    let why = |id: &str| {
        out.refused
            .iter()
            .find(|refused| refused.id == id)
            .map(|refused| refused.reason.clone())
            .expect(id)
    };
    assert!(why("unmerged").contains("not on the main checkout"));
    assert!(why("dirty").contains("uncommitted"));
    assert!(why("locked").contains("locked"));
    assert!(why("held").contains("pane"));
    assert!(why("fresh").contains("no commit of its own"));
    for id in ["unmerged", "dirty", "locked", "held", "fresh"] {
        assert!(why(id).ends_with("ask the person"), "{id}: {}", why(id));
    }
    assert!(why("nope").contains("no such worktree"));
    for path in [&unmerged, &dirty, &locked, &held, &fresh] {
        assert!(path.exists(), "{path:?} must still be there");
    }
}

#[test]
fn naming_a_safe_one_removes_it_and_only_it() {
    let Some(main) = repo("named") else { return };
    let a = worktree(&main, "a", true);
    deliver(&main, "a");
    let b = worktree(&main, "b", true);
    deliver(&main, "b");
    let ids = [a.to_string_lossy().into_owned()];
    let out = clean_safe(&main, &[], Some(&ids)).expect("clean");
    assert_eq!(out.removed.len(), 1);
    assert!(!a.exists() && b.exists());
}

#[test]
fn a_change_after_the_listing_is_caught_because_the_rule_is_read_again() {
    let Some(main) = repo("late") else { return };
    let wt = worktree(&main, "done", true);
    deliver(&main, "done");
    let listed = survey(&main, &[]).expect("survey");
    assert!(listed.merged[0].safe);
    write(&wt, "late.txt", "typed after the listing\n");
    let ids = [wt.to_string_lossy().into_owned()];
    let out = clean_safe(&main, &[], Some(&ids)).expect("clean");
    assert!(out.removed.is_empty());
    assert_eq!(out.refused.len(), 1);
    assert!(wt.exists());
}

#[test]
fn an_unmerged_worktree_goes_only_with_the_head_the_person_saw() {
    let Some(main) = repo("lost") else { return };
    let wip = worktree(&main, "wip", true);
    let listed = survey(&main, &[]).expect("survey");
    let head = listed.unmerged[0].head.clone().expect("head");

    // Not what was listed.
    let err = remove_unmerged(&main, &[], "wip", "0000000").unwrap_err();
    assert!(err.contains("changed since"), "{err}");
    // A pane in it.
    let pane = [wip.to_string_lossy().into_owned()];
    let err = remove_unmerged(&main, &pane, "wip", &head).unwrap_err();
    assert!(err.contains("pane"), "{err}");
    assert!(wip.exists());

    let removed = remove_unmerged(&main, &[], "wip", &head).expect("removed");
    assert!(removed.branch_deleted);
    assert!(!wip.exists());
    let branches = git::git_text(&main, &["branch", "--list"]).expect("branches");
    assert!(!branches.contains("wip"));
}

#[test]
fn a_merged_worktree_cannot_be_removed_as_an_unmerged_one() {
    let Some(main) = repo("notlost") else { return };
    let wt = worktree(&main, "done", true);
    deliver(&main, "done");
    let err = remove_unmerged(&main, &[], "done", "abc").unwrap_err();
    assert!(err.contains("not an unmerged worktree"), "{err}");
    assert!(wt.exists());
}

#[test]
fn naming_some_orphans_is_refused_because_prune_cannot_be_aimed() {
    let Some(main) = repo("orphans") else { return };
    let a = worktree(&main, "a", true);
    let b = worktree(&main, "b", true);
    std::fs::remove_dir_all(&a).expect("gone");
    std::fs::remove_dir_all(&b).expect("gone");
    let ids = ["a".to_string()];
    let out = clean_safe(&main, &[], Some(&ids)).expect("clean");
    assert!(out.pruned.is_empty());
    assert_eq!(out.refused.len(), 1);
    assert_eq!(survey(&main, &[]).expect("survey").orphans.len(), 2);
    // Naming them all, or none, prunes them.
    let out = clean_safe(&main, &[], None).expect("clean");
    assert_eq!(out.pruned.len(), 2);
}
