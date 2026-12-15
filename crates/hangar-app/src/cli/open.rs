//! `teskad <folder>` and `teskad .`: open a folder as a workspace.
//!
//! The folder is checked and normalised here, in the terminal's own working
//! folder, then one of two things happens:
//!
//! - Teskad is running: the folder goes to it over the local API
//!   (`POST /api/open_folder`, hangar-core `server.rs`), with the token of the
//!   endpoint file. The window brings the workspace forward, made if it had
//!   none, and this process returns with code 0. Nothing else is started, so
//!   no second copy ever writes `state.json`.
//! - Teskad is not running (no endpoint file, or one a crash left behind that
//!   nothing answers on): this process becomes the app and opens on the
//!   folder (`app::run`).
//!
//! # The updater
//!
//! `hangar-update` relaunches the program with the arguments it was started
//! with, `teskad <folder>` included, from the same working folder, so a
//! relative path still names the same folder. Run again, it finds the
//! workspace it made the first time and brings that forward: it adds nothing.
//!
//! # What is not covered
//!
//! The endpoint file is written once the app's server is up, a moment after
//! the process starts. A second `teskad <folder>` in that moment finds no
//! endpoint and starts a second app, as any second `teskad` does today: an
//! instance lock for the whole app is not part of this command.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::workspace_dialog::open_folder::OpenRequest;

use super::remote::{App, NOT_RUNNING};

/// The positional argument and the options that go with it, as
/// `teskad-node workspace add <folder> [--name] [--no-orchestrator]`.
#[derive(Debug, Clone)]
pub(crate) struct Folder {
    pub path: PathBuf,
    pub name: Option<String>,
    pub orchestrator: bool,
}

pub(super) enum Outcome {
    /// The running app opened it. What to tell the person.
    Handed(String),
    /// No app is running: this process starts it on that folder.
    Start(OpenRequest),
}

pub(super) fn resolve(folder: Folder) -> Result<Outcome, String> {
    let path = normalize(&folder.path)?;
    let request = OpenRequest {
        path,
        name: folder
            .name
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty()),
        orchestrator: folder.orchestrator,
    };
    let sent = hand_over(
        &request,
        |body| App::connect()?.request("POST", "/api/open_folder", Some(body)),
        STARTING_WAIT,
        Duration::from_millis(500),
    )?;
    Ok(match sent {
        Some(said) => Outcome::Handed(said),
        None => Outcome::Start(request),
    })
}

/// How long a copy that is starting is waited for: its window answers once the
/// state and the agents are in, which takes a second or two.
const STARTING_WAIT: Duration = Duration::from_secs(15);

/// What the app says while it is not ready (`app.rs`, `starting`).
const STARTING: &str = "still starting";

/// Hands the folder to the app through `send`. `Ok(None)` is an app that is
/// not running; one that is starting is asked again, every `pause`, for up to
/// `wait`.
fn hand_over(
    request: &OpenRequest,
    mut send: impl FnMut(Value) -> Result<Value, String>,
    wait: Duration,
    pause: Duration,
) -> Result<Option<String>, String> {
    let body = json!({
        "path": request.path,
        "name": request.name,
        "orchestrator": request.orchestrator,
    });
    let started = Instant::now();
    loop {
        match send(body.clone()) {
            Ok(answer) => return Ok(Some(said(&answer, &request.path))),
            Err(error) if error == NOT_RUNNING => return Ok(None),
            Err(error) if error.contains(STARTING) && started.elapsed() < wait => {
                std::thread::sleep(pause);
            }
            Err(error) => return Err(error),
        }
    }
}

/// The line printed once the app has opened the folder.
fn said(answer: &Value, path: &str) -> String {
    let name = answer["name"].as_str().unwrap_or(path);
    if answer["created"].as_bool().unwrap_or(false) {
        format!("Created the workspace {name} in Teskad ({path})")
    } else {
        format!("Brought the workspace {name} forward in Teskad")
    }
}

/// The folder as an absolute path with links followed, the form the app
/// compares workspaces by: relative paths and `.` resolve against the
/// terminal's working folder, spaces need nothing, a link to a folder is the
/// folder. A missing path or a file is an error that says which.
pub(crate) fn normalize(path: &Path) -> Result<String, String> {
    if path.as_os_str().is_empty() {
        return Err("the folder is empty: give a path, or . for the current folder".into());
    }
    let shown = path.display();
    let meta = std::fs::metadata(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => format!("{shown}: no such folder"),
        std::io::ErrorKind::PermissionDenied => format!("{shown}: permission denied"),
        _ => format!("{shown}: {error}"),
    })?;
    if !meta.is_dir() {
        return Err(format!(
            "{shown} is a file, not a folder: give the folder that holds it"
        ));
    }
    let real = std::fs::canonicalize(path).map_err(|error| format!("{shown}: {error}"))?;
    let real = without_verbatim_prefix(real);
    real.into_os_string()
        .into_string()
        .map_err(|_| format!("{shown}: the path is not valid text, Teskad cannot store it"))
}

/// Windows' `canonicalize` gives `\\?\C:\x`, which no workspace of the form
/// has and most tools do not take: back to `C:\x`. A network path
/// (`\\?\UNC\server\share`) is `\\server\share`.
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn a_folder_is_made_absolute() {
        let dir = dir();
        let real = std::fs::canonicalize(dir.path()).unwrap();
        let got = normalize(dir.path()).unwrap();
        assert_eq!(PathBuf::from(&got), real);
        assert!(Path::new(&got).is_absolute());
    }

    #[test]
    fn dot_and_relative_paths_name_the_working_folder() {
        let here = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        assert_eq!(PathBuf::from(normalize(Path::new(".")).unwrap()), here);
        // A relative path with `..` is the same folder as the absolute one.
        let name = here.file_name().unwrap();
        let back = Path::new("..").join(name);
        assert_eq!(PathBuf::from(normalize(&back).unwrap()), here);
    }

    #[test]
    fn a_trailing_separator_and_spaces_are_kept_out_or_in_as_they_should() {
        let dir = dir();
        let spaced = dir.path().join("my project (v2)");
        std::fs::create_dir(&spaced).unwrap();
        let with_slash = PathBuf::from(format!("{}/", spaced.display()));
        let want = std::fs::canonicalize(&spaced).unwrap();
        assert_eq!(PathBuf::from(normalize(&spaced).unwrap()), want);
        assert_eq!(PathBuf::from(normalize(&with_slash).unwrap()), want);
        assert!(normalize(&spaced).unwrap().ends_with("my project (v2)"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_is_the_folder() {
        let dir = dir();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(normalize(&link).unwrap(), normalize(&real).unwrap());
    }

    #[test]
    fn a_missing_folder_and_a_file_are_clear_errors() {
        let dir = dir();
        let missing = dir.path().join("nope");
        let error = normalize(&missing).unwrap_err();
        assert!(error.contains("no such folder"), "{error}");
        assert!(error.contains("nope"), "{error}");

        let file = dir.path().join("a.txt");
        std::fs::write(&file, "x").unwrap();
        let error = normalize(&file).unwrap_err();
        assert!(error.contains("is a file, not a folder"), "{error}");

        assert!(normalize(Path::new("")).unwrap_err().contains("empty"));
    }

    #[test]
    fn the_verbatim_prefix_of_windows_goes() {
        let plain = |text: &str| without_verbatim_prefix(PathBuf::from(text));
        assert_eq!(plain(r"\\?\C:\work\shop"), PathBuf::from(r"C:\work\shop"));
        assert_eq!(
            plain(r"\\?\UNC\srv\share\x"),
            PathBuf::from(r"\\srv\share\x")
        );
        assert_eq!(plain("/home/me/shop"), PathBuf::from("/home/me/shop"));
        assert_eq!(plain(r"\\?\Volume{1}\x"), PathBuf::from(r"\\?\Volume{1}\x"));
    }

    fn request() -> OpenRequest {
        OpenRequest {
            path: "/home/me/shop".into(),
            name: Some("Shop".into()),
            orchestrator: false,
        }
    }

    fn quick(answers: Vec<Result<Value, String>>) -> (Result<Option<String>, String>, Vec<Value>) {
        let asked = RefCell::new(Vec::new());
        let mut answers = answers.into_iter();
        let got = hand_over(
            &request(),
            |body| {
                asked.borrow_mut().push(body);
                answers.next().expect("asked more often than expected")
            },
            Duration::from_secs(5),
            Duration::from_millis(1),
        );
        (got, asked.into_inner())
    }

    #[test]
    fn a_running_app_is_sent_the_folder_with_the_options() {
        let (got, asked) = quick(vec![Ok(json!({ "name": "Shop", "created": true }))]);
        assert_eq!(
            got.unwrap().unwrap(),
            "Created the workspace Shop in Teskad (/home/me/shop)"
        );
        assert_eq!(
            asked,
            vec![json!({ "path": "/home/me/shop", "name": "Shop", "orchestrator": false })]
        );
    }

    #[test]
    fn an_existing_workspace_is_brought_forward_not_created() {
        let (got, _) = quick(vec![Ok(json!({ "name": "Shop", "created": false }))]);
        assert_eq!(
            got.unwrap().unwrap(),
            "Brought the workspace Shop forward in Teskad"
        );
    }

    #[test]
    fn no_app_running_means_this_process_starts_it() {
        let (got, asked) = quick(vec![Err(NOT_RUNNING.to_string())]);
        assert_eq!(got.unwrap(), None);
        assert_eq!(asked.len(), 1);
    }

    #[test]
    fn an_app_that_is_starting_is_asked_again() {
        let (got, asked) = quick(vec![
            Err("Teskad is still starting. Try again in a moment.".into()),
            Err("Teskad is still starting. Try again in a moment.".into()),
            Ok(json!({ "name": "Shop", "created": true })),
        ]);
        assert!(got.unwrap().is_some());
        assert_eq!(asked.len(), 3);
    }

    #[test]
    fn a_refusal_of_the_app_is_the_error() {
        let (got, asked) = quick(vec![Err("/x is not a folder".into())]);
        assert_eq!(got.unwrap_err(), "/x is not a folder");
        assert_eq!(asked.len(), 1);
    }

    #[test]
    fn an_app_that_never_gets_ready_is_given_up_on() {
        let mut tries = 0;
        let got = hand_over(
            &request(),
            |_| {
                tries += 1;
                Err("Teskad is still starting.".into())
            },
            Duration::from_millis(20),
            Duration::from_millis(5),
        );
        assert!(got.unwrap_err().contains("still starting"));
        assert!(tries >= 2);
    }
}
