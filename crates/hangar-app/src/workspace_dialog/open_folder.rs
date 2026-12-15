//! `teskad <folder>`: a folder given on the command line becomes the workspace
//! in front, made the way the « new workspace » form makes it, or reused when
//! a workspace already sits on it.
//!
//! Two doors lead here. A freshly started app takes the folder from its own
//! arguments (`app::run`), once the state and the agent detection are in. An
//! app that is already running takes it from a second `teskad <folder>`, which
//! asks over the local API (`hangar_core::server::OPEN_FOLDER`) instead of
//! opening a second window that would write the same `state.json`.
//!
//! The rules, so that the form and the command agree:
//!
//! - the same folder is never added twice: a workspace whose folder is this
//!   one, by name or through a link, is the one brought forward;
//! - a new workspace starts as the form's default does: one pane, the
//!   orchestrator's agent (`folder::orchestrator_of`), or a shell when no
//!   agent is installed or `--no-orchestrator` is given;
//! - the name is the folder's own unless `--name` says otherwise (the form's
//!   rule too). `--name` renames nothing that already exists.

use std::path::Path;

use serde_json::{Value, json};

use crate::state::{Model, WsId};

use super::folder::{self, DEFAULT_LAYOUT, FolderForm, Installed, Start};
use super::make_workspace;

/// What a `teskad <folder>` asks for. The path is absolute and normalised by
/// the caller (`cli/open.rs`), and checked again by the API route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRequest {
    pub path: String,
    pub name: Option<String>,
    pub orchestrator: bool,
}

/// What opening did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    /// A workspace already sat on the folder.
    Existing(WsId),
    /// The folder had none: one was made.
    Created(WsId),
}

impl Opened {
    pub fn id(&self) -> &WsId {
        match self {
            Opened::Existing(id) | Opened::Created(id) => id,
        }
    }
}

impl OpenRequest {
    /// The arguments of the API route's request to the window.
    pub fn from_args(args: &Value) -> Result<OpenRequest, String> {
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty())
            .ok_or("missing 'path'")?;
        Ok(OpenRequest {
            path: path.to_string(),
            name: args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string),
            orchestrator: args
                .get("orchestrator")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        })
    }
}

/// The answer given to the second copy of the program, for its message.
pub fn answer(m: &Model, opened: &Opened) -> Value {
    json!({
        "id": opened.id(),
        "name": m.workspace(opened.id()).map(|ws| ws.name.as_str()),
        "created": matches!(opened, Opened::Created(_)),
    })
}

/// The workspace on `path`, if any. A workspace a node runs has a folder of
/// another machine, which means nothing here.
pub fn existing(m: &Model, path: &str) -> Option<WsId> {
    pick(
        m.state()
            .workspaces
            .iter()
            .filter(|ws| !ws.is_hosted())
            .map(|ws| (ws.id.as_str(), ws.cwd.as_str())),
        path,
    )
}

/// The first of `workspaces` (id, folder) that sits on `path`.
fn pick<'a>(mut workspaces: impl Iterator<Item = (&'a str, &'a str)>, path: &str) -> Option<WsId> {
    workspaces
        .find(|(_, cwd)| same_folder(cwd, path))
        .map(|(id, _)| id.to_string())
}

/// Whether two paths are one folder: the same text up to separators, a
/// trailing one and (on Windows) case, or the same folder once links are
/// followed. A workspace made by hand keeps the path as it was typed, which
/// may be a link or carry a trailing slash.
pub fn same_folder(a: &str, b: &str) -> bool {
    let plain = |path: &str| {
        let path = path.trim_end_matches(['\\', '/']);
        if cfg!(windows) {
            path.replace('\\', "/").to_lowercase()
        } else {
            path.to_string()
        }
    };
    if plain(a) == plain(b) {
        return true;
    }
    let canonical = |path: &str| std::fs::canonicalize(Path::new(path)).ok();
    match (canonical(a), canonical(b)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// Opens the folder: the workspace on it, or a new one. The caller brings it
/// to the front (`Intent::ActivateWorkspace`).
pub fn open(m: &mut Model, request: &OpenRequest) -> Opened {
    if let Some(id) = existing(m, &request.path) {
        return Opened::Existing(id);
    }
    let installed = Installed::of(
        crate::state::types::AgentKind::ALL
            .into_iter()
            .filter(|kind| crate::shell::setup::installed(m, *kind)),
    );
    let orchestrator = folder::orchestrator_of(None, m.settings(), &installed);
    let start = if request.orchestrator {
        folder::start_of(false, orchestrator.is_some())
    } else {
        Start::Shell
    };
    let workers = folder::workers_of(None, m.settings(), &installed);
    let agents = folder::agents_of(start, orchestrator, workers, m.settings());
    let draft = folder::draft_of(&FolderForm {
        name: request.name.as_deref().unwrap_or(""),
        cwd: &request.path,
        roots: &[],
        start,
        orchestrator,
        layout: DEFAULT_LAYOUT,
        assignments: &[],
        shell_id: None,
        kits: &[],
    })
    .expect("a request has a folder");
    match make_workspace(m, draft, None, None, start, agents, None) {
        Some(id) => Opened::Created(id),
        // The store only refuses a draft without a folder.
        None => unreachable!("a workspace was made from a folder"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;

    fn model() -> Model {
        let mut model = Model::default();
        model.hydrate(AppState::default());
        model
    }

    fn request(path: &str) -> OpenRequest {
        OpenRequest {
            path: path.into(),
            name: None,
            orchestrator: true,
        }
    }

    #[test]
    fn a_folder_without_a_workspace_creates_one_named_after_it() {
        let mut m = model();
        let opened = open(&mut m, &request("/home/me/dev/shop"));
        let Opened::Created(id) = opened else {
            panic!("{opened:?}")
        };
        let ws = m.workspace(&id).unwrap();
        assert_eq!(ws.cwd, "/home/me/dev/shop");
        assert_eq!(ws.name, "shop");
        assert_eq!(ws.panes.len(), 1);
    }

    #[test]
    fn a_name_is_used_only_for_a_workspace_that_is_made() {
        let mut m = model();
        let mut named = request("/home/me/dev/shop");
        named.name = Some("Boutique".into());
        let id = open(&mut m, &named).id().clone();
        assert_eq!(m.workspace(&id).unwrap().name, "Boutique");

        named.name = Some("Autre".into());
        assert_eq!(open(&mut m, &named), Opened::Existing(id.clone()));
        assert_eq!(m.workspace(&id).unwrap().name, "Boutique");
    }

    #[test]
    fn the_same_folder_is_never_added_twice() {
        let mut m = model();
        let first = open(&mut m, &request("/home/me/dev/shop")).id().clone();
        let again = open(&mut m, &request("/home/me/dev/shop"));
        assert_eq!(again, Opened::Existing(first.clone()));
        // A trailing separator is the same folder.
        let slash = open(&mut m, &request("/home/me/dev/shop/"));
        assert_eq!(slash, Opened::Existing(first));
        assert_eq!(m.state().workspaces.len(), 1);
    }

    #[test]
    fn another_folder_is_another_workspace() {
        let mut m = model();
        let shop = open(&mut m, &request("/home/me/dev/shop")).id().clone();
        let hangar = open(&mut m, &request("/home/me/dev/hangar"));
        assert!(matches!(&hangar, Opened::Created(id) if *id != shop));
        assert_eq!(m.state().workspaces.len(), 2);
    }

    #[test]
    fn without_an_orchestrator_the_workspace_starts_with_a_shell() {
        let mut m = model();
        m.ui.claude_installed = true;
        let mut plain = request("/home/me/dev/shop");
        plain.orchestrator = false;
        let id = open(&mut m, &plain).id().clone();
        assert_eq!(
            m.workspace(&id).unwrap().panes[0].agent,
            crate::state::types::AgentId::Shell
        );
        let with = open(&mut m, &request("/home/me/dev/other"));
        assert_eq!(
            m.workspace(with.id()).unwrap().panes[0].agent,
            crate::state::types::AgentId::Claude
        );
    }

    #[test]
    fn a_workspace_a_node_runs_is_not_on_this_computers_folder() {
        let at = |id: &'static str, cwd: &'static str| (id, cwd);
        let list = [at("a", "/srv/shop"), at("b", "/home/me/shop")];
        assert_eq!(pick(list.into_iter(), "/home/me/shop"), Some("b".into()));
        assert_eq!(pick(list.into_iter(), "/home/me/none"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_folder_of_a_workspace_is_that_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let mut m = model();
        let id = open(&mut m, &request(&real.to_string_lossy())).id().clone();
        assert_eq!(
            open(&mut m, &request(&link.to_string_lossy())),
            Opened::Existing(id)
        );
    }

    #[test]
    fn the_api_arguments_are_read_with_the_forms_defaults() {
        let read = |args| OpenRequest::from_args(&args);
        assert_eq!(
            read(json!({ "path": "/a" })).unwrap(),
            OpenRequest {
                path: "/a".into(),
                name: None,
                orchestrator: true
            }
        );
        assert_eq!(
            read(json!({ "path": "/a", "name": " X ", "orchestrator": false })).unwrap(),
            OpenRequest {
                path: "/a".into(),
                name: Some("X".into()),
                orchestrator: false
            }
        );
        assert_eq!(read(json!({ "name": "X" })).unwrap_err(), "missing 'path'");
        assert!(read(json!({ "path": " " })).is_err());
        assert_eq!(
            read(json!({ "path": "/a", "name": null })).unwrap().name,
            None
        );
    }

    #[test]
    fn the_answer_names_the_workspace_and_says_whether_it_was_made() {
        let mut m = model();
        let made = open(&mut m, &request("/home/me/dev/shop"));
        let said = answer(&m, &made);
        assert_eq!(said["name"], "shop");
        assert_eq!(said["created"], true);
        let reopened = open(&mut m, &request("/home/me/dev/shop"));
        let again = answer(&m, &reopened);
        assert_eq!(again["created"], false);
        assert_eq!(again["id"], said["id"]);
    }
}
