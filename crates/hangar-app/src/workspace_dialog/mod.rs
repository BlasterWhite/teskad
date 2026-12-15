//! P8: Workspace creation.
//!
//! Ports WorkspaceDialog.tsx (with WorkspaceKitsDialog and the worktree-hooks
//! section). Read inventory-frontend.md §2.1/11 and
//! crates/hangar-app/PACKAGES.md.
//!
//! One form, no wizard steps. A *Source* control switches between two sets of
//! fields: an existing folder (or a `.code-workspace` file) with the agents to
//! start in it, and a Git repository to clone first (`git_flow`, called as the
//! person: no consent to ask, they just chose).
//!
//! Files: `folder` (the folder half of the form, as data), `git_form` (the
//! status of the Git half), `hooks` (the worktree hooks section), `view` (the
//! dialog), `kits_dialog` (the kits of an existing workspace).

pub mod folder;
pub mod git_form;
pub mod hooks;
mod kits_dialog;
pub mod open_folder;
mod sweep;
#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;
mod view;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use hangar_engine::accounts::{DEFAULT_CHOICE, read_account_choice};
use hangar_i18n::{Key, Translator, args};
use iced::widget::{Id, operation};
use iced::{Element, Subscription, Task};

use crate::ctx::Ctx;
use crate::git_flow::AppDeps;
use crate::git_flow::clone::{
    CloneProgress, ParseResult, clean_repo_input, is_progress_of, new_clone_job_id,
    overall_percent, parse_repo_input,
};
use crate::git_flow::flow::{FromGitOutcome, FromGitRequest};
use crate::git_flow::paths::{projects_folder_of, resolve_parent};
use crate::message::{GitOrigin, Intent, Message};
use crate::services::{CoreEvent, Services, dialogs};
use crate::shell::{Notice, Overlay};
use crate::state::types::{AgentId, AgentKind, WorkspaceFolder, WorkspaceKit};
use crate::state::{Model, Patch, StoreAction, WsId};

use folder::{FolderForm, Installed, Root, Workers};
use git_form::{FormKey, FromGitForm, FromGitStatus, from_git_key, from_git_status, one_line};
use hooks::{HookField, HooksDraft};

/// The pause in the typing after which an address is read.
const PARSE_DELAY: Duration = Duration::from_millis(250);
/// How often a cancel is asked again while the clone has not started yet. It
/// is asked until it lands or the flow ends: the job only exists once the
/// ownership checks (`gh api`, with no short timeout) are through, and a Stop
/// given up on before that would let the clone go ahead.
const STOP_RETRY: Duration = Duration::from_millis(200);

/// Tokens of `.code-workspace` reads, unique for the whole run: a `State` reset
/// by the dialog reopening must not hand an old read's token out again.
static READS: AtomicU64 = AtomicU64::new(1);

/// What the dialog creates a workspace from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Source {
    #[default]
    Folder,
    Git,
}

/// The folder half of the form.
#[derive(Debug)]
struct Folder {
    cwd: String,
    /// Empty until a `.code-workspace` is loaded; `cwd` is one of these.
    roots: Vec<Root>,
    /// A workspace file found next to the folder that was just picked.
    suggestion: Option<String>,
    /// The `.code-workspace` read whose answer the form waits for. A read for
    /// a folder since changed, or for a form since reset, is not applied.
    reading: Option<u64>,
    file_error: Option<String>,
    shell_id: Option<String>,
    layout: u8,
    /// One entry per pane: the source of truth the counters and the preview
    /// share.
    assignments: Vec<AgentId>,
    /// The orchestrator's agent, once picked; until then the default (D20,
    /// `folder::orchestrator_of`).
    orchestrator: Option<AgentKind>,
    /// What the workers run, once picked; until then the settings' default
    /// (`folder::workers_of`).
    workers: Option<Workers>,
    /// The account picked for the workspace, by the agent it is one of. The
    /// picker lists the accounts of the agent the orchestrator runs, and
    /// each agent's pick is kept while the person switches between them;
    /// only that of the orchestrator's agent is saved.
    accounts: HashMap<AgentKind, String>,
    hooks: HooksDraft,
    /// « More options » is unfolded. Folding it keeps what was chosen there.
    more: bool,
    /// The panes are the ones chosen under « More options » (`layout`,
    /// `assignments`) rather than the default orchestrator.
    custom: bool,
    /// Whether the folder is a Git repository, and for which folder: a check
    /// answered for a folder since left is not shown.
    repo: Option<(String, bool)>,
}

impl Default for Folder {
    fn default() -> Self {
        Folder {
            cwd: String::new(),
            roots: Vec::new(),
            suggestion: None,
            reading: None,
            file_error: None,
            shell_id: None,
            layout: folder::DEFAULT_LAYOUT,
            assignments: folder::initial_assignments(folder::DEFAULT_LAYOUT),
            orchestrator: None,
            workers: None,
            accounts: HashMap::new(),
            hooks: HooksDraft::default(),
            more: false,
            custom: false,
            repo: None,
        }
    }
}

impl Folder {
    /// Whether the folder is known not to be a Git repository.
    fn not_a_repo(&self) -> bool {
        matches!(&self.repo, Some((cwd, false)) if *cwd == self.cwd)
    }
}

/// What reading an address said, and of which address.
#[derive(Debug, Clone)]
struct Parsed {
    input: String,
    result: ParseResult,
}

/// The Git half of the form.
#[derive(Debug, Default)]
struct Git {
    repo: String,
    /// The folder typed in the dialog; empty follows the setting, then the
    /// current workspace.
    parent: String,
    parsed: Option<Parsed>,
    /// Bumped by every edit of the address, so that a reading asked for an
    /// older one is not believed.
    generation: u64,
    running: bool,
    progress: Option<CloneProgress>,
    error: Option<String>,
    /// The job the dialog follows and cancels.
    job: Option<String>,
    /// Raised when that job's flow has ended, which is what stops a Stop
    /// still waiting for the job to exist.
    ended: Option<Arc<AtomicBool>>,
    cancelled: bool,
    /// When the clone began and the last tick since: the sweep of the
    /// indeterminate bar is the difference.
    began: Option<Instant>,
    beat: Option<Instant>,
}

impl Git {
    /// Whether the bar has nothing to measure yet: the clone runs, and git
    /// has not given a percentage the bar can use.
    fn indeterminate(&self) -> bool {
        self.running
            && self
                .progress
                .as_ref()
                .and_then(|progress| overall_percent(&progress.phase, progress.percent))
                .is_none()
    }

    /// How far into its animation the indeterminate bar is.
    fn sweep_elapsed(&self) -> Duration {
        match (self.began, self.beat) {
            (Some(began), Some(beat)) => beat.saturating_duration_since(began),
            _ => Duration::ZERO,
        }
    }

    /// What was said about the address as it is now, never about an older
    /// one.
    fn parse(&self) -> Option<&ParseResult> {
        self.parsed
            .as_ref()
            .filter(|parsed| parsed.input == clean_repo_input(&self.repo))
            .map(|parsed| &parsed.result)
    }
}

/// Where the workspace runs (experiment `nodes`): this computer, or a
/// connected node, whose folders are listed through its API (`GET
/// /node/fs`) instead of the system's folder dialog, and which clones a
/// repository itself.
#[derive(Debug, Default)]
struct Place {
    /// The node chosen; `None` is this computer.
    node: Option<String>,
    /// The list of machines is open under « Runs on », when there are
    /// enough of them for it to be a list (`view::machines`).
    picking: bool,
    /// The node's folders are on show under « Clone into », to pick one.
    browsing: bool,
    /// The node's folder listed, once its answer came.
    listing: Option<crate::nodes::remote::Listing>,
    /// A listing asked for and not answered yet: its number.
    listing_asked: Option<u64>,
    error: Option<String>,
}

/// Numbers of the node folder listings, unique for the whole run.
static LISTINGS: AtomicU64 = AtomicU64::new(1);

/// The package's UI state; lives in `App.pkg.workspace_dialog`.
#[derive(Debug, Default)]
pub struct State {
    source: Source,
    name: String,
    folder: Folder,
    place: Place,
    git: Git,
    /// The workspace whose kits are open (`Overlay::KitsDialog`).
    kits: Option<kits_dialog::KitsDialog>,
    /// The navigator folder the new workspace is filed in, when the form was
    /// opened from one (`Intent::NewWorkspaceInFolder`).
    in_folder: Option<String>,
    /// The agents found on this machine, asked again each time the dialog
    /// opens ([`detect_agents`]) and kept from one opening to the next;
    /// `None` until the first answer. What the window finds meanwhile is
    /// added to it ([`State::installed`]).
    installed: Option<Installed>,
}

/// The package's shared read-model, which other packages may read; lives in
/// `Model.live.workspace_dialog`.
///
/// Nothing yet: the kits chosen for a workspace being made are P14's
/// (`kits::draft_kits`), read when the form is sent.
#[derive(Debug, Default)]
pub struct Live;

/// The package's messages, routed by the shell as `Message::WorkspaceDialog(Msg)`.
#[derive(Debug, Clone)]
pub enum Msg {
    // The whole form.
    Source(Source),
    Name(String),
    /// Return, or the footer's button. Carries the kits picked in the section
    /// (`kits::draft_kits`), which only the view can read: they are P14's
    /// state, and `update` does not see another package's. Empty for a clone.
    Submit(Vec<WorkspaceKit>),
    /// The footer's Cancel.
    Cancel,
    /// The close cross, the veil and Escape: refused while a clone runs.
    Dismiss,

    /// The agents found on this machine, asked when the dialog opens.
    AgentsFound(Vec<AgentKind>),

    // The folder half.
    Cwd(String),
    Browse,
    Picked(Option<PathBuf>),
    BrowseFile,
    FilePicked(Option<PathBuf>),
    /// `find_code_workspace` answered for the folder `for_cwd`.
    Suggestion {
        for_cwd: String,
        found: Option<String>,
    },
    UseSuggestion,
    DismissSuggestion,
    /// A `.code-workspace` was read, for the read numbered `read`.
    FileRead {
        read: u64,
        path: String,
        result: Result<Vec<Root>, String>,
    },
    PickRoot(String),
    Shell(Option<String>),
    Layout(u8),
    More(AgentId),
    Less(AgentId),
    Cycle(usize),
    /// The orchestrator's agent (« Starts with »).
    Orchestrator(AgentKind),
    /// What the workers run (« More options »).
    Workers(Workers),
    Hook(HookField, String),
    /// Folds or unfolds « More options ».
    MoreOptions,
    /// `true`: the panes chosen under « More options »; `false`: the default
    /// orchestrator.
    Custom(bool),
    /// `git_repo_info` answered for the folder `for_cwd`.
    RepoChecked {
        for_cwd: String,
        repo: bool,
    },
    /// The workspace account picker (`accounts::workspace_picker`).
    Account(Option<String>),

    // The Git half.
    Repo(String),
    Parent(String),
    BrowseParent,
    ParentPicked(Option<PathBuf>),
    ParseDue(u64),
    Parsed {
        generation: u64,
        input: String,
        result: ParseResult,
    },
    /// The flow ended (the job it ran under, to tell it from an older one).
    GitDone {
        job: String,
        outcome: FromGitOutcome,
    },
    Stop,
    /// The tick that moves the indeterminate bar.
    Tick(Instant),

    // The kits dialog.
    KitsHook(HookField, String),

    // Where it runs (experiment `nodes`).
    /// This computer (`None`) or a connected node.
    Place(Option<String>),
    /// The list of machines under « Runs on », opened or closed.
    PlaceList(bool),
    /// The node answered the clone it was asked for under `job`.
    NodeCloned {
        job: String,
        node: String,
        result: Result<crate::nodes::engine::Cloned, crate::nodes::engine::CloneRefusal>,
    },
    /// A folder of the node to list and pick: `None` is its home.
    NodeFolder(Option<String>),
    NodeListed {
        asked: u64,
        result: Result<crate::nodes::remote::Listing, String>,
    },
}

/// The repository field (`autoFocus` in the web app, when Git is the source).
pub(crate) fn repo_id() -> Id {
    Id::new("workspace-dialog-repo")
}

/// The dialog is the overlay in front.
fn on_top(m: &Model) -> bool {
    m.ui.overlays.last() == Some(&Overlay::WorkspaceDialog)
}

/// Closes the dialog, if it is the overlay in front.
fn close(m: &Model) -> Task<Message> {
    if on_top(m) {
        Task::done(Message::Intent(Intent::CloseOverlay))
    } else {
        Task::none()
    }
}

fn notice(text: String) -> Task<Message> {
    Task::done(Message::Intent(Intent::Notice(Notice::Agent(text))))
}

impl State {
    /// The destination of a clone: the folder typed, else the setting, else
    /// the parent of the folder of the workspace in front. On a node: the
    /// folder typed or picked there, else `projects` in its home.
    fn parent_for(&self, m: &Model) -> Option<String> {
        if let Some(node) = &self.place.node {
            return node_parent(&self.git.parent, m, node);
        }
        resolve_parent(
            Some(&self.git.parent),
            projects_folder_of(m.settings()).as_deref(),
            m.active_workspace().map(|ws| ws.cwd.as_str()),
        )
    }

    fn git_status(&self, m: &Model) -> FromGitStatus {
        from_git_status(&FromGitForm {
            input: &self.git.repo,
            parse: self.git.parse(),
            parent: self.parent_for(m).as_deref(),
            running: self.git.running,
        })
    }

    /// A clean form, as when the dialog opens. What the machine said of its
    /// agents stays: it is asked again, and meanwhile is likelier right
    /// than nothing.
    fn reset(&mut self) {
        let installed = self.installed.take();
        *self = State::default();
        self.installed = installed;
    }

    /// The agents the pickers offer: those the dialog found as it opened,
    /// and those the window has found since (`shell::setup::installed`,
    /// which the setup sheet keeps current): an agent installed from the
    /// form's « Set up » link is offered as soon as the sheet closes, without
    /// the form being opened again. Until the dialog's look has answered,
    /// every one: the form then starts as it did before it asked, with an
    /// orchestrator.
    pub(crate) fn installed(&self, m: &Model) -> Installed {
        let Some(found) = &self.installed else {
            return Installed::every();
        };
        Installed::of(
            AgentKind::ALL
                .into_iter()
                .filter(|kind| found.has(*kind) || crate::shell::setup::installed(m, *kind)),
        )
    }

    /// The agent the orchestrator runs (D20); `None` without an agent.
    pub(crate) fn orchestrator(&self, m: &Model) -> Option<AgentKind> {
        folder::orchestrator_of(self.folder.orchestrator, m.settings(), &self.installed(m))
    }

    /// What the workers run, as the form shows it.
    pub(crate) fn workers(&self, m: &Model) -> Workers {
        folder::workers_of(self.folder.workers, m.settings(), &self.installed(m))
    }

    /// The folder the workspace is filed in, while it exists.
    pub(crate) fn target_folder<'a>(&self, m: &'a Model) -> Option<&'a WorkspaceFolder> {
        let id = self.in_folder.as_deref()?;
        m.state().folders.iter().find(|folder| folder.id == id)
    }

    /// The account of `kind` picked for the workspace, if any: `None`, it
    /// follows its folder's, else the default; [`DEFAULT_CHOICE`], the
    /// default over the folder's.
    pub(crate) fn picked_account(&self, kind: AgentKind) -> Option<&str> {
        self.folder.accounts.get(&kind).map(String::as_str)
    }

    /// The account the orchestrator of the workspace made here runs on when
    /// the person picks none: its folder's, of the agent it runs, read and
    /// never copied (`AccountLevels::of_kind`). Not for a workspace its node
    /// runs: it has no folder level. The account picker offers it first
    /// (« Folder default (Pro) »), and « Default » is then a choice of its
    /// own (`DEFAULT_CHOICE`).
    pub(crate) fn inherited_account<'a>(&self, m: &'a Model) -> Option<&'a str> {
        if self.place.node.is_some() {
            return None;
        }
        let kind = self.orchestrator(m)?;
        let id = self.target_folder(m)?.account(kind)?.trim();
        (!id.is_empty()).then_some(id)
    }
}

/// Where a node clones when no folder was typed or picked: `projects` in
/// its home, made by the clone when it is not there. `None` while the node
/// is not connected, which is when its home is known.
fn node_parent(typed: &str, m: &Model, node: &str) -> Option<String> {
    let typed = typed.trim();
    if !typed.is_empty() {
        return Some(typed.to_owned());
    }
    match m.live.nodes.status(node) {
        crate::nodes::NodeStatus::Connected { info, .. } if !info.home.is_empty() => {
            Some(format!("{}/projects", info.home.trim_end_matches('/')))
        }
        _ => None,
    }
}

pub fn update(st: &mut State, m: &mut Model, sv: &Services, msg: Msg) -> Task<Message> {
    match msg {
        // The two that start or stop a clone are the only ones that reach
        // the services; the rest of the form is `form`.
        Msg::Submit(_) if st.source == Source::Git => match st.place.node.clone() {
            Some(node) => start_git_on_node(st, m, &node),
            None => start_git(st, m, sv),
        },
        Msg::Stop => stop_clone(st, m),
        msg => form(st, m, msg),
    }
}

/// Everything the form does that needs no service: it only reads and writes
/// the dialog's state and the model.
fn form(st: &mut State, m: &mut Model, msg: Msg) -> Task<Message> {
    let t = Translator::new(m.locale());
    match msg {
        Msg::Source(source) => {
            if st.git.running {
                return Task::none();
            }
            let changed = st.source != source;
            st.source = source;
            // The node's folders were listed for the other source: its
            // folder is the workspace's, a clone's is the one it lands in.
            let mut listed = Task::none();
            if changed && st.place.node.is_some() {
                st.place = Place {
                    node: st.place.node.take(),
                    ..Place::default()
                };
                if source == Source::Folder {
                    let shown = Some(st.folder.cwd.clone()).filter(|cwd| !cwd.is_empty());
                    listed = list_node_folder(st, m, shown);
                }
            }
            // Reading the address follows the source, as the web app's effect
            // did.
            if source == Source::Git {
                // `autoFocus` of the repository field, which mounts with this
                // source. The dialog's layer already puts the keyboard in
                // the first field when it opens (the folder, or the
                // repository when a clone is still showing); only a switch
                // made inside the open dialog needs asking.
                return Task::batch([listed, schedule_parse(st), operation::focus(repo_id())]);
            }
            listed
        }
        Msg::Name(name) => {
            if !st.git.running {
                st.name = name;
            }
            Task::none()
        }
        Msg::Submit(kits) => match st.source {
            // Started by `update`, which has the services.
            Source::Git => Task::none(),
            Source::Folder => submit_folder(st, m, &kits),
        },
        Msg::Cancel => close(m),
        Msg::Dismiss => {
            if st.git.running {
                Task::none()
            } else {
                close(m)
            }
        }

        // ── where it runs ──
        Msg::PlaceList(open) => {
            st.place.picking = open && !st.git.running;
            Task::none()
        }
        Msg::Place(node) => {
            st.place.picking = false;
            if st.place.node == node || st.git.running {
                return Task::none();
            }
            // A machine that cannot be reached cannot be given a workspace.
            if node
                .as_deref()
                .is_some_and(|node| crate::nodes::client(m, node).is_none())
            {
                return Task::none();
            }
            // A folder of one machine means nothing on another.
            st.folder = Folder::default();
            st.git.parent.clear();
            st.git.error = None;
            st.place = Place {
                node,
                ..Place::default()
            };
            if st.place.node.is_some() && st.source == Source::Folder {
                list_node_folder(st, m, None)
            } else {
                Task::none()
            }
        }
        Msg::NodeFolder(path) => list_node_folder(st, m, path),
        Msg::NodeListed { asked, result } => {
            if st.place.listing_asked != Some(asked) {
                return Task::none();
            }
            st.place.listing_asked = None;
            match result {
                Ok(listing) => {
                    st.place.error = None;
                    // The folder listed is the one picked: the workspace's,
                    // or the one a clone lands in.
                    match st.source {
                        Source::Folder => st.folder.cwd = listing.path.clone(),
                        Source::Git => st.git.parent = listing.path.clone(),
                    }
                    st.place.listing = Some(listing);
                }
                Err(error) => st.place.error = Some(error),
            }
            Task::none()
        }

        // ── the folder half ──
        Msg::Cwd(cwd) => {
            st.folder.cwd = cwd;
            // A folder typed by hand is not the loaded file's any more: its
            // other roots would go out with a workspace they are not part of,
            // and its pending read or suggestion is for another folder.
            st.folder.roots.clear();
            st.folder.reading = None;
            st.folder.suggestion = None;
            check_repo(st)
        }
        Msg::Browse => Task::perform(
            dialogs::pick_folder(t.t(Key::CreateFolderDialog).into_owned(), None),
            |picked| Message::WorkspaceDialog(Msg::Picked(picked)),
        ),
        Msg::Picked(None) => Task::none(),
        Msg::Picked(Some(path)) => {
            let selected = path.to_string_lossy().into_owned();
            st.folder.cwd = selected.clone();
            st.folder.roots.clear();
            st.folder.file_error = None;
            st.folder.suggestion = None;
            st.folder.reading = None;
            // Only auto-fill the name while the user has not typed their own.
            if st.name.trim().is_empty() {
                st.name = folder::basename(&selected);
            }
            // A folder holding a workspace file is usually meant to be opened
            // through it — usually, not always, so this is offered rather
            // than applied.
            let for_cwd = selected.clone();
            let suggest = Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || {
                        hangar_core::workspace_file::find_code_workspace(selected)
                    })
                    .await
                    .ok()
                    .flatten()
                },
                move |found| {
                    Message::WorkspaceDialog(Msg::Suggestion {
                        for_cwd: for_cwd.clone(),
                        found,
                    })
                },
            );
            Task::batch([suggest, check_repo(st)])
        }
        Msg::BrowseFile => Task::perform(
            dialogs::pick_file(
                t.t(Key::CreateFileDialog).into_owned(),
                Some((
                    t.t(Key::CreateFileFilter).into_owned(),
                    vec!["code-workspace".to_string()],
                )),
            ),
            |picked| Message::WorkspaceDialog(Msg::FilePicked(picked)),
        ),
        Msg::FilePicked(None) => Task::none(),
        Msg::FilePicked(Some(path)) => read_workspace_file(st, path.to_string_lossy().into_owned()),
        Msg::Suggestion { for_cwd, found } => {
            // Late, for a folder the form has moved on from (or a form reset
            // since): it would offer another folder's file for this one.
            if for_cwd == st.folder.cwd {
                st.folder.suggestion = found;
            }
            Task::none()
        }
        Msg::UseSuggestion => match st.folder.suggestion.clone() {
            Some(path) => read_workspace_file(st, path),
            None => Task::none(),
        },
        Msg::DismissSuggestion => {
            st.folder.suggestion = None;
            Task::none()
        }
        Msg::FileRead { read, path, result } => {
            if st.folder.reading != Some(read) {
                return Task::none();
            }
            st.folder.reading = None;
            match result {
                Err(_) => st.folder.file_error = Some(path),
                Ok(found) => {
                    st.folder.suggestion = None;
                    st.folder.file_error = None;
                    // Terminals need a folder that is really there, so a file
                    // whose first entry is missing on this machine falls
                    // through to the first one that is not.
                    if let Some(main) = folder::main_root(&found) {
                        st.folder.cwd = main.path.clone();
                    }
                    st.folder.roots = found;
                    if st.name.trim().is_empty() {
                        st.name = folder::workspace_file_name(&path);
                    }
                    return check_repo(st);
                }
            }
            Task::none()
        }
        Msg::PickRoot(path) => {
            if st
                .folder
                .roots
                .iter()
                .any(|root| root.path == path && root.exists)
            {
                st.folder.cwd = path;
                return check_repo(st);
            }
            Task::none()
        }
        Msg::Shell(id) => {
            st.folder.shell_id = id;
            Task::none()
        }
        Msg::Layout(layout) => {
            if folder::LAYOUTS.contains(&layout) {
                st.folder.layout = layout;
                folder::resize(&mut st.folder.assignments, layout);
            }
            Task::none()
        }
        // An agent that is not installed is greyed: nothing to add.
        Msg::More(agent) => {
            if st.installed(m).runs(agent) {
                folder::add_agent(&mut st.folder.assignments, agent);
            }
            Task::none()
        }
        Msg::Less(agent) => {
            folder::remove_agent(&mut st.folder.assignments, agent);
            Task::none()
        }
        Msg::Cycle(index) => {
            let installed = st.installed(m);
            folder::cycle_cell(&mut st.folder.assignments, index, &installed);
            Task::none()
        }
        Msg::Orchestrator(kind) => {
            if st.installed(m).has(kind) {
                st.folder.orchestrator = Some(kind);
            }
            Task::none()
        }
        Msg::Workers(workers) => {
            let offered = match workers {
                Workers::Same => true,
                Workers::Agent(kind) => st.installed(m).has(kind),
            };
            if offered {
                st.folder.workers = Some(workers);
            }
            Task::none()
        }
        Msg::AgentsFound(found) => {
            st.installed = Some(Installed::of(found));
            Task::none()
        }
        Msg::Hook(field, text) => {
            st.folder.hooks.set(field, text);
            Task::none()
        }
        Msg::Account(id) => {
            // A pick among the accounts of the agent the orchestrator runs.
            if let Some(kind) = st.orchestrator(m) {
                match id {
                    Some(id) => {
                        st.folder.accounts.insert(kind, id);
                    }
                    None => {
                        st.folder.accounts.remove(&kind);
                    }
                }
            }
            Task::none()
        }
        Msg::MoreOptions => {
            st.folder.more = !st.folder.more;
            Task::none()
        }
        Msg::Custom(custom) => {
            st.folder.custom = custom;
            Task::none()
        }
        Msg::RepoChecked { for_cwd, repo } => {
            // Late, for a folder the form has moved on from: kept with the
            // folder it is about, and shown only for that one.
            if for_cwd == st.folder.cwd {
                st.folder.repo = Some((for_cwd, repo));
            }
            Task::none()
        }

        // ── the Git half ──
        Msg::Repo(repo) => {
            if st.git.running {
                return Task::none();
            }
            st.git.repo = repo;
            schedule_parse(st)
        }
        Msg::Parent(parent) => {
            if !st.git.running {
                st.git.parent = parent;
            }
            Task::none()
        }
        // On a node, the folders are the node's, listed in the form.
        Msg::BrowseParent if st.place.node.is_some() => {
            if st.git.running {
                return Task::none();
            }
            st.place.browsing = !st.place.browsing;
            if !st.place.browsing {
                return Task::none();
            }
            let typed = Some(st.git.parent.trim().to_owned()).filter(|typed| !typed.is_empty());
            list_node_folder(st, m, typed)
        }
        Msg::BrowseParent => Task::perform(
            dialogs::pick_folder(t.t(Key::CreateGitParentDialog).into_owned(), None),
            |picked| Message::WorkspaceDialog(Msg::ParentPicked(picked)),
        ),
        Msg::ParentPicked(picked) => {
            if let Some(path) = picked {
                st.git.parent = path.to_string_lossy().into_owned();
            }
            Task::none()
        }
        Msg::ParseDue(generation) => {
            if generation != st.git.generation || st.source != Source::Git {
                return Task::none();
            }
            let input = clean_repo_input(&st.git.repo).to_string();
            if input.is_empty() {
                return Task::none();
            }
            // Rust reads the address; a pause in the typing is enough to ask.
            Task::perform(
                async move {
                    let result = parse_repo_input(&input);
                    (input, result)
                },
                move |(input, result)| {
                    Message::WorkspaceDialog(Msg::Parsed {
                        generation,
                        input,
                        result,
                    })
                },
            )
        }
        Msg::Parsed {
            generation,
            input,
            result,
        } => {
            if generation == st.git.generation {
                st.git.parsed = Some(Parsed { input, result });
            }
            Task::none()
        }
        Msg::GitDone { job, outcome } => git_done(st, m, t, &job, outcome),
        Msg::NodeCloned { job, node, result } => node_cloned(st, m, t, &job, &node, result),
        // Started by `update`.
        Msg::Stop => Task::none(),
        Msg::Tick(at) => {
            st.git.beat = Some(at);
            Task::none()
        }

        // ── the kits dialog ──
        Msg::KitsHook(field, text) => {
            let Some(kits) = &mut st.kits else {
                return Task::none();
            };
            kits.hooks.set(field, text);
            let ws = kits.ws.clone();
            let hooks = kits.hooks.clean();
            // Live: each change is the workspace's, as the web app saved it.
            m.apply(StoreAction::UpdateWorkspace(
                ws,
                Patch::new(move |workspace: &mut crate::state::Workspace| {
                    workspace.worktree_hooks = hooks.clone();
                }),
            ));
            Task::none()
        }
    }
}

/// Reads the address again after a pause in the typing.
fn schedule_parse(st: &mut State) -> Task<Message> {
    st.git.generation += 1;
    if st.source != Source::Git || clean_repo_input(&st.git.repo).is_empty() {
        return Task::none();
    }
    let generation = st.git.generation;
    Task::perform(async { tokio::time::sleep(PARSE_DELAY).await }, move |()| {
        Message::WorkspaceDialog(Msg::ParseDue(generation))
    })
}

/// Asks whether the folder of the form is a Git repository: an orchestrator
/// in one that is not has its workers share the folder, which the form says.
/// A folder of a node is not this machine's to look at.
fn check_repo(st: &mut State) -> Task<Message> {
    let cwd = st.folder.cwd.clone();
    if cwd.is_empty() || st.place.node.is_some() {
        return Task::none();
    }
    let for_cwd = cwd.clone();
    Task::perform(
        async move {
            let info = hangar_core::git::git_repo_info(cwd).await;
            info.installed && info.is_repo
        },
        move |repo| {
            Message::WorkspaceDialog(Msg::RepoChecked {
                for_cwd: for_cwd.clone(),
                repo,
            })
        },
    )
}

/// What the workspace of the form starts with.
fn start_of(st: &State, m: &Model) -> folder::Start {
    folder::start_of(st.folder.custom, st.orchestrator(m).is_some())
}

/// Asks which agents this machine has (`hangar_core::agent::detect`, quick:
/// nothing is run), off the UI thread; the answer comes back as
/// `Msg::AgentsFound`.
fn detect_agents() -> Task<Message> {
    Task::perform(
        async {
            tokio::task::spawn_blocking(|| {
                AgentKind::ALL
                    .into_iter()
                    .filter(|kind| hangar_core::agent::detect::installed(*kind))
                    .collect::<Vec<_>>()
            })
            .await
            .ok()
        },
        |found| {
            found.map_or(Message::Noop, |found| {
                Message::WorkspaceDialog(Msg::AgentsFound(found))
            })
        },
    )
}

/// Splits a `.code-workspace` into the folder to open in and the rest. Only
/// the latest read is applied (`Folder::reading`).
fn read_workspace_file(st: &mut State, path: String) -> Task<Message> {
    let read = READS.fetch_add(1, Ordering::Relaxed);
    st.folder.reading = Some(read);
    let file = path.clone();
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || {
                hangar_core::workspace_file::read_code_workspace(file).map(|roots| {
                    roots
                        .into_iter()
                        .map(|root| Root {
                            name: root.name,
                            path: root.path,
                            exists: root.exists,
                        })
                        .collect::<Vec<_>>()
                })
            })
            .await
            .map_err(|err| err.to_string())
            .and_then(|read| read)
        },
        move |result| Message::WorkspaceDialog(Msg::FileRead { read, path, result }),
    )
}

/// Lists `path` (the home when `None`) of the node chosen; the answer
/// comes back as `Msg::NodeListed`, and the folder listed is the one picked.
fn list_node_folder(st: &mut State, m: &Model, path: Option<String>) -> Task<Message> {
    let Some(node) = st.place.node.clone() else {
        return Task::none();
    };
    let Some(client) = crate::nodes::client(m, &node) else {
        let label = crate::nodes::label(m, &node);
        st.place.error = Some(
            Translator::new(m.locale())
                .t_with(Key::NodesPaneAway, &args!("node" => label.as_str()))
                .into_owned(),
        );
        return Task::none();
    };
    let asked = LISTINGS.fetch_add(1, Ordering::Relaxed);
    st.place.listing_asked = Some(asked);
    Task::perform(
        async move { crate::nodes::remote::list_folder(&client, path.as_deref()).await },
        move |result| Message::WorkspaceDialog(Msg::NodeListed { asked, result }),
    )
}

/// « Clone and create workspace » on a node: the node clones, with its own
/// access to the repository, into the folder picked there; its answer
/// comes back as `Msg::NodeCloned`, its progress as a local clone's does
/// (the node's events, which carry the job).
fn start_git_on_node(st: &mut State, m: &mut Model, node: &str) -> Task<Message> {
    let status = st.git_status(m);
    let (Some(parent), Some(ParseResult::Ok { repo })) =
        (st.parent_for(m), st.git.parse().cloned())
    else {
        return Task::none();
    };
    if from_git_key("Enter", status) != Some(FormKey::Start) {
        return Task::none();
    }
    let Some(client) = crate::nodes::client(m, node) else {
        let label = crate::nodes::label(m, node);
        st.git.error = Some(
            Translator::new(m.locale())
                .t_with(Key::NodesPaneAway, &args!("node" => label.as_str()))
                .into_owned(),
        );
        return Task::none();
    };
    let job = new_clone_job_id();
    st.git.job = Some(job.clone());
    st.git.ended = Some(Arc::new(AtomicBool::new(false)));
    st.git.cancelled = false;
    st.git.error = None;
    st.git.progress = None;
    st.git.running = true;
    st.git.began = Some(Instant::now());
    st.git.beat = st.git.began;
    st.place.browsing = false;
    let node = node.to_owned();
    let asked = job.clone();
    Task::perform(
        async move {
            let folder = crate::git_flow::clone::default_clone_folder(&repo.name);
            crate::nodes::engine::clone(&client, &repo.url, &parent, folder, &asked).await
        },
        move |result| {
            Message::WorkspaceDialog(Msg::NodeCloned {
                job: job.clone(),
                node: node.clone(),
                result,
            })
        },
    )
}

/// The node answered its clone. Cloned: the workspace is made on the
/// folder, one pane of the default orchestrator's agent (D20) that is its
/// orchestrator as a local clone's is, and handed to the node as its own.
/// Refused: git's words are shown, and that the node may lack access when
/// git was the one to fail.
fn node_cloned(
    st: &mut State,
    m: &mut Model,
    t: Translator,
    job: &str,
    node: &str,
    result: Result<crate::nodes::engine::Cloned, crate::nodes::engine::CloneRefusal>,
) -> Task<Message> {
    if st.git.job.as_deref() != Some(job) {
        return Task::none();
    }
    st.git.job = None;
    if let Some(ended) = st.git.ended.take() {
        ended.store(true, Ordering::SeqCst);
    }
    st.git.running = false;
    let label = crate::nodes::label(m, node);
    let cloned = match result {
        Ok(cloned) => cloned,
        Err(refusal) => {
            let text = if st.git.cancelled || refusal.kind == "cancelled" {
                t.t(Key::CreateGitCancelled).into_owned()
            } else {
                let key = if refusal.kind == "failed" {
                    Key::NodesCloneFailedAccess
                } else {
                    Key::NodesCloneFailed
                };
                let reason = one_line(&refusal.reason, 160);
                t.t_with(
                    key,
                    &args!(
                        "node" => label.as_str(),
                        "reason" => reason.trim_end_matches('.'),
                    ),
                )
                .into_owned()
            };
            return if on_top(m) {
                st.git.error = Some(text);
                Task::none()
            } else {
                Task::done(Message::Intent(Intent::Notice(Notice::Problem(text))))
            };
        }
    };
    // A workspace of that node on that folder already: it is shown.
    let existing = m
        .state()
        .workspaces
        .iter()
        .find(|ws| ws.node.as_deref() == Some(node) && ws.cwd == cloned.path)
        .map(|ws| ws.id.clone());
    if let Some(id) = existing {
        return Task::batch([
            notice(
                t.t_with(
                    Key::CreateGitExisting,
                    &args!("path" => cloned.path.as_str()),
                )
                .into_owned(),
            ),
            close(m),
            Task::done(Message::Intent(Intent::ActivateWorkspace(id))),
        ]);
    }
    // The clone form offers no choice of agents: the defaults (D20), read
    // from the agents of this machine, as the dialog knows no other's yet
    // (a node's own agents are T29's).
    let orchestrator = folder::orchestrator_of(None, m.settings(), &st.installed(m));
    let start = folder::start_of(false, orchestrator.is_some());
    let workers = folder::workers_of(None, m.settings(), &st.installed(m));
    let agents = folder::agents_of(start, orchestrator, workers, m.settings());
    let Some(mut draft) = folder::draft_of(&FolderForm {
        name: &st.name,
        cwd: &cloned.path,
        roots: &[],
        start,
        orchestrator,
        layout: folder::DEFAULT_LAYOUT,
        assignments: &[],
        shell_id: None,
        kits: &[],
    }) else {
        return Task::none();
    };
    // Filed where the dialog says, as a clone on this computer is.
    draft.folder_id = st.in_folder.clone();
    let mut tasks = vec![close(m)];
    if cloned.reused {
        tasks.push(notice(
            t.t_with(Key::CreateGitReused, &args!("path" => cloned.path.as_str()))
                .into_owned(),
        ));
    }
    if let Some(id) = make_workspace(m, draft, Some(node.to_owned()), None, start, agents, None) {
        tasks.push(Task::done(Message::Intent(Intent::ActivateWorkspace(id))));
    }
    Task::batch(tasks)
}

/// The workspace of `draft` made, on node `remote` when one is given: it
/// is then the node's own from the start, handed over as it stands with
/// the ids it was just given, and runs there whether this computer is on
/// or not. Nothing of it starts here meanwhile; were the node to refuse
/// it, it is taken back out and the reason shown.
///
/// `account`: the account picked, and the agent it is one of.
fn make_workspace(
    m: &mut Model,
    draft: crate::state::WorkspaceDraft,
    remote: Option<String>,
    hooks: Option<crate::state::types::WorktreeHooks>,
    start: folder::Start,
    agents: Option<folder::Agents>,
    account: Option<(AgentKind, String)>,
) -> Option<WsId> {
    let id = m.apply(StoreAction::AddWorkspace(draft)).workspace?;
    // The account picked goes in its agent's field (T13), which the draft
    // has no room for: set as the workspace is made, before anything
    // launches in it and before a node is handed it.
    if let Some((kind, account)) = account {
        m.apply(StoreAction::UpdateWorkspace(
            id.clone(),
            Patch::new(move |workspace: &mut crate::state::Workspace| {
                *workspace.account_mut(kind) = read_account_choice(Some(&account));
            }),
        ));
    }
    // Before its terminals start: they start on the node.
    if let Some(node) = remote.clone() {
        m.apply(StoreAction::UpdateWorkspace(
            id.clone(),
            Patch::new(move |workspace: &mut crate::state::Workspace| {
                workspace.node = Some(node.clone());
            }),
        ));
    }
    if let Some(hooks) = hooks {
        m.apply(StoreAction::UpdateWorkspace(
            id.clone(),
            Patch::new(move |workspace: &mut crate::state::Workspace| {
                workspace.worktree_hooks = Some(hooks.clone());
            }),
        ));
    }
    // The agents chosen are the workspace's own (T13's fields), so that its
    // workers and the next orchestrator made for it run them.
    if let Some(agents) = agents {
        m.apply(StoreAction::UpdateWorkspace(
            id.clone(),
            Patch::new(move |workspace: &mut crate::state::Workspace| {
                let mut orchestration = workspace.orchestration.clone().unwrap_or_default();
                orchestration.orchestrator_agent = agents.orchestrator;
                orchestration.worker_agent = agents.workers;
                workspace.orchestration = Some(orchestration);
            }),
        ));
    }
    // In the same update as the creation, before the pane mounts: it
    // launches as the orchestrator it was made to be, with Hangar's
    // server. The new workspace opens in the panes view, as any other.
    if start == folder::Start::Orchestrator {
        crate::orchestration_ui::actions::pin_first_pane(m, &id);
    }
    if remote.is_some() {
        crate::nodes::hosted::hand_over(m, &id, crate::nodes::hosted::Handover::Created);
    }
    Some(id)
}

fn submit_folder(st: &mut State, m: &mut Model, kits: &[WorkspaceKit]) -> Task<Message> {
    let remote = st.place.node.clone();
    // A workspace on a node takes no kit: kits of remote files come later.
    let kits: &[WorkspaceKit] = if remote.is_some() { &[] } else { kits };
    let orchestrator = st.orchestrator(m);
    let start = start_of(st, m);
    let agents = folder::agents_of(start, orchestrator, st.workers(m), m.settings());
    // The account picked among those of the orchestrator's agent, for that
    // agent. « Default » over a folder's account means nothing to a
    // workspace its node runs: it has no folder level.
    let account = orchestrator
        .and_then(|kind| Some((kind, st.picked_account(kind)?.to_string())))
        .filter(|(_, id)| remote.is_none() || id != DEFAULT_CHOICE);
    let Some(mut draft) = folder::draft_of(&FolderForm {
        name: &st.name,
        cwd: &st.folder.cwd,
        roots: &st.folder.roots,
        start,
        orchestrator,
        layout: st.folder.layout,
        assignments: &st.folder.assignments,
        shell_id: st.folder.shell_id.as_deref(),
        kits,
    }) else {
        return Task::none();
    };
    // Filed where the form was opened from (a folder removed meanwhile: the
    // store files it nowhere).
    draft.folder_id = st.in_folder.clone();
    let mut tasks = vec![close(m)];
    let hooks = folder::hooks_of(&st.folder.hooks);
    if let Some(id) = make_workspace(m, draft, remote, hooks, start, agents, account) {
        // The new workspace is the one in front, and its terminals start.
        tasks.push(Task::done(Message::Intent(Intent::ActivateWorkspace(id))));
    }
    Task::batch(tasks)
}

/// « Clone and create workspace »: the flow of `git_flow`, called as the
/// person. The dialog picks the folder and the job id it follows and cancels.
fn start_git(st: &mut State, m: &mut Model, sv: &Services) -> Task<Message> {
    let status = st.git_status(m);
    let Some(parent) = st.parent_for(m) else {
        return Task::none();
    };
    if from_git_key("Enter", status) != Some(FormKey::Start) {
        return Task::none();
    }
    let job = new_clone_job_id();
    st.git.job = Some(job.clone());
    st.git.ended = Some(Arc::new(AtomicBool::new(false)));
    st.git.cancelled = false;
    st.git.error = None;
    st.git.progress = None;
    st.git.running = true;
    st.git.began = Some(Instant::now());
    st.git.beat = st.git.began;
    let request = FromGitRequest {
        repo: st.git.repo.clone(),
        name: Some(st.name.trim().to_string()).filter(|name| !name.is_empty()),
        parent: None,
        origin: GitOrigin::Person,
        asker_cwd: m.active_workspace().map(|ws| ws.cwd.clone()),
    };
    let deps = AppDeps::new(sv)
        .clone_into(parent)
        .job(job.clone())
        .file_in(st.in_folder.clone());
    Task::perform(
        async move { crate::git_flow::run(&request, &deps).await },
        move |outcome| {
            Message::WorkspaceDialog(Msg::GitDone {
                job: job.clone(),
                outcome,
            })
        },
    )
}

fn git_done(
    st: &mut State,
    m: &mut Model,
    t: Translator,
    job: &str,
    outcome: FromGitOutcome,
) -> Task<Message> {
    if st.git.job.as_deref() != Some(job) {
        return Task::none();
    }
    st.git.job = None;
    if let Some(ended) = st.git.ended.take() {
        ended.store(true, Ordering::SeqCst);
    }
    st.git.running = false;
    let visible = on_top(m);
    match outcome {
        FromGitOutcome::Refused { reason, .. } => {
            let text = if st.git.cancelled {
                t.t(Key::CreateGitCancelled).into_owned()
            } else {
                t.t_with(
                    Key::CreateGitFailed,
                    &args!("reason" => one_line(&reason, 160).as_str()),
                )
                .into_owned()
            };
            if visible {
                st.git.error = Some(text);
                Task::none()
            } else {
                // The dialog was closed meanwhile: the person is told where
                // they are.
                Task::done(Message::Intent(Intent::Notice(Notice::Problem(text))))
            }
        }
        FromGitOutcome::Existing { workspace, .. } => Task::batch([
            notice(
                t.t_with(
                    Key::CreateGitExisting,
                    &args!("path" => workspace.cwd.as_str()),
                )
                .into_owned(),
            ),
            close(m),
        ]),
        FromGitOutcome::Created {
            workspace,
            reused_folder,
            ..
        } => {
            let told = if reused_folder {
                notice(
                    t.t_with(
                        Key::CreateGitReused,
                        &args!("path" => workspace.cwd.as_str()),
                    )
                    .into_owned(),
                )
            } else {
                Task::none()
            };
            Task::batch([told, close(m)])
        }
    }
}

/// Stops the clone. It may not have started yet (the address is being
/// checked): asked again until it lands or the flow ends.
fn stop_clone(st: &mut State, m: &Model) -> Task<Message> {
    st.git.cancelled = true;
    let Some(job) = st.git.job.clone() else {
        return Task::none();
    };
    let ended = st
        .git
        .ended
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    // A clone a node makes is stopped there, asked the same way.
    if let Some(node) = st.place.node.as_deref() {
        let Some(client) = crate::nodes::client(m, node) else {
            return Task::none();
        };
        return Task::perform(
            async move {
                while !ended.load(Ordering::SeqCst)
                    && !crate::nodes::engine::clone_cancel(&client, &job).await
                {
                    tokio::time::sleep(STOP_RETRY).await;
                }
            },
            |()| Message::Noop,
        );
    }
    Task::perform(
        cancel_until(job, ended, STOP_RETRY, |job| {
            hangar_core::git_clone::git_clone_cancel(job.to_string())
        }),
        |_| Message::Noop,
    )
}

/// Asks `cancel` for `job` every `retry` until it says it cancelled it
/// (`true`) or the flow has `ended` (`false`).
async fn cancel_until(
    job: String,
    ended: Arc<AtomicBool>,
    retry: Duration,
    mut cancel: impl FnMut(&str) -> bool,
) -> bool {
    loop {
        if cancel(&job) {
            return true;
        }
        if ended.load(Ordering::SeqCst) {
            return false;
        }
        tokio::time::sleep(retry).await;
    }
}

pub fn subscription(st: &State, m: &Model) -> Subscription<Message> {
    // The moving bar needs a frame now and then; nothing else in the dialog
    // does, so the tick runs only while it is on show.
    if st.source == Source::Git && st.git.indeterminate() && on_top(m) {
        iced::time::every(sweep::TICK).map(|at| Message::WorkspaceDialog(Msg::Tick(at)))
    } else {
        Subscription::none()
    }
}

/// Every intent, after the shell's own handling of it: `Some` when this
/// package acted on it.
pub fn on_intent(
    st: &mut State,
    m: &mut Model,
    _sv: &Services,
    intent: &Intent,
) -> Option<Task<Message>> {
    match intent {
        Intent::OpenOverlay(Overlay::WorkspaceDialog) => {
            opened(st);
            Some(detect_agents())
        }
        // Opened as any other way does: the machine's agents asked again.
        Intent::OpenOnAnotherMachine(ws) => {
            Some(Task::batch([open_elsewhere(st, m, ws), detect_agents()]))
        }
        Intent::NewWorkspaceInFolder(folder) => {
            open_in_folder(st, m, folder);
            Some(Task::none())
        }
        Intent::OpenOverlay(Overlay::KitsDialog(ws)) | Intent::OpenKitsDialog(ws) => {
            st.kits = kits_dialog::KitsDialog::open(m, ws);
            Some(Task::none())
        }
        _ => None,
    }
}

/// Every core event, after the shell's own handling of it.
pub fn on_event(
    st: &mut State,
    _m: &mut Model,
    _sv: &Services,
    event: &CoreEvent,
) -> Option<Task<Message>> {
    match event {
        CoreEvent::GitCloneProgress(progress) => follow(st, progress).then(Task::none),
        _ => None,
    }
}

/// The dialog opens to put the repository of workspace `ws` on one more
/// machine: its address in the repository field, « Runs on » on the first
/// machine that has no checkout of it. A clone still running keeps the
/// dialog as it is.
fn open_elsewhere(st: &mut State, m: &Model, ws: &str) -> Task<Message> {
    use crate::nodes::repos::{self, Elsewhere};
    if st.git.running {
        return Task::none();
    }
    st.reset();
    let Some(Elsewhere::Ready { repo, place }) =
        m.workspace(ws).and_then(|ws| repos::elsewhere(m, ws))
    else {
        return Task::none();
    };
    st.source = Source::Git;
    st.git.repo = repo;
    st.place.node = place;
    schedule_parse(st)
}

/// The dialog opens: the form starts clean, unless a clone is still running
/// from when it was closed, which shows its progress again. (The kits section
/// empties its own draft when the same intent reaches it.)
fn opened(st: &mut State) {
    if !st.git.running {
        st.reset();
    }
}

/// The « + » of a navigator folder: the shell has opened the form as any
/// other way does (`Intent::OpenOverlay`, so it is clean and the kits section
/// too), and the workspace is filed in `folder`. A clone still running keeps
/// the dialog as it was, its folder included: what the dialog says is where
/// that clone goes. Nothing either when the dialog did not open (the Claude
/// Code setup came first) or the folder is gone.
fn open_in_folder(st: &mut State, m: &Model, folder: &str) {
    if st.git.running || !on_top(m) {
        return;
    }
    if m.state().folders.iter().any(|entry| entry.id == folder) {
        st.in_folder = Some(folder.to_string());
    }
}

/// Keeps the progress of the clone this dialog follows (the bus carries every
/// clone's). Returns whether it was that one's.
fn follow(st: &mut State, progress: &CloneProgress) -> bool {
    match st.git.job.as_deref() {
        Some(job) if is_progress_of(progress, job) => {
            st.git.progress = Some(progress.clone());
            true
        }
        _ => false,
    }
}

/// `Overlay::WorkspaceDialog`: a new workspace. Embeds
/// `accounts::workspace_picker` and `kits::workspace_section`.
pub fn view<'a>(st: &'a State, ctx: Ctx<'a>) -> Element<'a, Message> {
    view::dialog(st, ctx)
}

/// `Overlay::KitsDialog`: a workspace's kits, around `kits::workspace_section`.
pub fn kits_dialog_view<'a>(st: &'a State, ctx: Ctx<'a>, ws: &'a WsId) -> Element<'a, Message> {
    kits_dialog::view(st.kits.as_ref().filter(|kits| kits.ws == *ws), ctx, ws)
}
