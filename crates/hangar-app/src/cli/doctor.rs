//! `teskad doctor`: check the installation and say what to fix.
//!
//! Every check is a plain function from what was read (a file's text, whether
//! a port answered, the path of the running binary) to a [`Check`], so the unit
//! tests feed them made-up inputs; [`gather`] is the only place that touches
//! the machine. A line is `ok`, `warn` or `fail`, with one sentence that says
//! what to do; the exit code is 1 when at least one line is `fail`.
//!
//! What doctor never does: open a window, start the app, write a file, or make
//! a network request. The only connection it makes is one TCP connect to the
//! port the app's endpoint file names, on this machine, to see if it answers
//! (nothing is sent, the token is not read). The latest version is shown only
//! when something already knows it locally; the updater keeps it in memory, so
//! today the line says it is not known.

use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use clap::Args as ClapArgs;
use hangar_core::agent::AgentKind;
use hangar_core::endpoint::Endpoint;
use serde::Serialize;
use serde_json::Value;

#[cfg(test)]
mod tests;

#[derive(ClapArgs, Debug)]
pub(crate) struct Args {
    /// Print JSON instead of text
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Level {
    Ok,
    Warn,
    Fail,
}

impl Level {
    fn word(self) -> &'static str {
        match self {
            Level::Ok => "ok",
            Level::Warn => "warn",
            Level::Fail => "fail",
        }
    }
}

/// One line of the report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct Check {
    /// What was checked: `agent claude`, `mcp /path/to/project`, `endpoint`…
    check: String,
    level: Level,
    /// One sentence: what was found, and what to do when it is not ok.
    message: String,
}

impl Check {
    fn new(check: impl Into<String>, level: Level, message: impl Into<String>) -> Self {
        Self {
            check: check.into(),
            level,
            message: message.into(),
        }
    }
}

#[derive(Debug, Serialize)]
struct Report {
    /// False when at least one check is `fail`.
    ok: bool,
    checks: Vec<Check>,
}

impl Report {
    fn new(checks: Vec<Check>) -> Self {
        Self {
            ok: !checks.iter().any(|c| c.level == Level::Fail),
            checks,
        }
    }

    fn text(&self) -> String {
        let mut out = String::new();
        for check in &self.checks {
            out.push_str(&format!(
                "[{}]{} {}: {}\n",
                check.level.word(),
                " ".repeat(5 - check.level.word().len()),
                check.check,
                check.message
            ));
        }
        let count = |level| self.checks.iter().filter(|c| c.level == level).count();
        out.push_str(&format!(
            "\n{} ok, {} warn, {} fail\n",
            count(Level::Ok),
            count(Level::Warn),
            count(Level::Fail)
        ));
        out
    }
}

pub(super) fn run(args: Args) -> ExitCode {
    let report = Report::new(gather());
    if args.json {
        match serde_json::to_string_pretty(&report) {
            Ok(json) => println!("{json}"),
            Err(error) => {
                eprintln!("teskad doctor: {error}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        print!("{}", report.text());
    }
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

// ---------------------------------------------------------------------------
// Reading the machine
// ---------------------------------------------------------------------------

fn gather() -> Vec<Check> {
    let mut checks = Vec::new();

    let found: Vec<_> = AgentKind::ALL
        .iter()
        .map(|kind| (kind.info().label, find_agent(*kind)))
        .collect();
    checks.extend(agents(&found));

    let data = hangar_core::paths::Paths::from_env().app_data_dir().ok();
    let state_path = data.as_ref().map(|dir| dir.join("state.json"));
    checks.push(data_dir(data.as_deref()));
    let state_text = state_path.as_deref().and_then(read_file);
    checks.push(state_file(state_text.as_ref()));

    let folders = match &state_text {
        Some(Ok(text)) => workspace_folders(text),
        _ => Vec::new(),
    };
    let exe = hangar_core::executable::stable().unwrap_or_default();
    checks.extend(mcp_configs(&folders, &exe));

    let endpoint = hangar_core::endpoint::read();
    let reachable = endpoint.as_ref().is_some_and(|e| answers(e.port));
    checks.push(endpoint_check(endpoint.as_ref(), reachable));

    checks.push(update(env!("CARGO_PKG_VERSION"), None));
    checks
}

fn find_agent(kind: AgentKind) -> Option<Found> {
    use hangar_core::install::agent;
    let on_path = agent::on_path(kind);
    let is_on_path = on_path.is_some();
    let path = on_path.or_else(|| agent::find(kind))?;
    let version = version_of(&path);
    Some(Found {
        path,
        on_path: is_on_path,
        version,
    })
}

/// `None` when the file is not there, the error as text when it cannot be read.
fn read_file(path: &Path) -> Option<Result<String, String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Some(Ok(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => Some(Err(error.to_string())),
    }
}

/// Whether something listens on `port` of this machine. Nothing is sent.
fn answers(port: u16) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_ok()
}

/// The version `<path> --version` prints, if it answers within 5 seconds.
fn version_of(path: &Path) -> Option<String> {
    let mut child = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("NO_COLOR", "1")
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    parse_version(out.lines().next()?)
}

/// The version number in a `--version` line: the last word that starts with a
/// digit (`codex-cli 0.131.0` gives `0.131.0`, `2.1.3 (Claude Code)` gives `2.1.3`).
fn parse_version(line: &str) -> Option<String> {
    line.split_whitespace()
        .rev()
        .map(|word| word.trim_start_matches('v'))
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))
        .map(str::to_string)
}

/// The folders `state.json` lists as workspaces (the root and the extra roots)
/// that still exist on disk.
fn workspace_folders(state: &str) -> Vec<PathBuf> {
    let Ok(doc) = serde_json::from_str::<Value>(state.trim_start_matches('\u{feff}')) else {
        return Vec::new();
    };
    let mut folders: Vec<PathBuf> = Vec::new();
    for workspace in doc
        .get("workspaces")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let root = workspace.get("cwd").and_then(Value::as_str);
        let extra = workspace
            .get("extraRoots")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str);
        for folder in root.into_iter().chain(extra).filter(|f| !f.is_empty()) {
            let folder = PathBuf::from(folder);
            if folder.is_absolute() && folder.is_dir() && !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }
    folders
}

// ---------------------------------------------------------------------------
// The checks
// ---------------------------------------------------------------------------

/// An agent CLI found on this machine.
#[derive(Debug, Clone)]
pub(super) struct Found {
    path: PathBuf,
    on_path: bool,
    version: Option<String>,
}

/// Claude Code and Codex. One missing is a warning; none at all is a failure:
/// there is nothing for Teskad to run in a pane.
pub(super) fn agents(found: &[(&str, Option<Found>)]) -> Vec<Check> {
    let none = found.iter().all(|(_, f)| f.is_none());
    found
        .iter()
        .map(|(label, found)| {
            let name = format!("agent {}", label.to_lowercase());
            match found {
                Some(Found {
                    path,
                    on_path: true,
                    version,
                }) => Check::new(
                    name,
                    Level::Ok,
                    format!(
                        "{} at {}",
                        version.as_deref().unwrap_or("version unknown"),
                        path.display()
                    ),
                ),
                Some(Found { path, version, .. }) => Check::new(
                    name,
                    Level::Warn,
                    format!(
                        "{} found at {} but not in your PATH: add its folder to PATH so a terminal finds it too",
                        version.as_deref().unwrap_or("version unknown"),
                        path.display()
                    ),
                ),
                None if none => Check::new(
                    name,
                    Level::Fail,
                    format!("{label} not found, and no other agent CLI either: install one, then open a new terminal so PATH is read again"),
                ),
                None => Check::new(
                    name,
                    Level::Warn,
                    format!("{label} not found in PATH: install it to use it in Teskad, or ignore this if you do not need it"),
                ),
            }
        })
        .collect()
}

/// The data folder: missing is normal before the first launch.
pub(super) fn data_dir(dir: Option<&Path>) -> Check {
    let name = "data folder";
    let Some(dir) = dir else {
        return Check::new(
            name,
            Level::Fail,
            "no home directory was found: set HOME (or USERPROFILE on Windows), or TESKAD_DATA_ROOT",
        );
    };
    if !dir.exists() {
        return Check::new(
            name,
            Level::Ok,
            format!(
                "{} does not exist yet: it is created the first time the app starts",
                dir.display()
            ),
        );
    }
    match std::fs::read_dir(dir) {
        Ok(_) => Check::new(name, Level::Ok, dir.display().to_string()),
        Err(error) => Check::new(
            name,
            Level::Fail,
            format!(
                "cannot read {} ({error}): check that your user owns it and can open it",
                dir.display()
            ),
        ),
    }
}

/// `state.json`, as [`read_file`] returned it.
pub(super) fn state_file(text: Option<&Result<String, String>>) -> Check {
    let name = "state.json";
    let Some(read) = text else {
        return Check::new(name, Level::Ok, "no state.json yet: nothing has been saved");
    };
    match read {
        Err(error) => Check::new(
            name,
            Level::Fail,
            format!(
                "cannot be read ({error}): check the file's permissions, the app cannot restore your workspaces without it"
            ),
        ),
        Ok(text) => match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
            Ok(doc) if doc.is_object() => {
                let count = doc
                    .get("workspaces")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                Check::new(name, Level::Ok, format!("readable, {count} workspace(s)"))
            }
            Ok(_) => Check::new(
                name,
                Level::Fail,
                "is not a JSON object: restore it from a backup, or the app sets it aside and starts empty",
            ),
            Err(error) => Check::new(
                name,
                Level::Fail,
                format!(
                    "is not valid JSON ({error}): restore it from a backup, or the app sets it aside and starts empty"
                ),
            ),
        },
    }
}

/// The `.mcp.json` of every known workspace: the failing ones are listed one
/// by one, the good ones in a single line.
pub(super) fn mcp_configs(folders: &[PathBuf], exe: &Path) -> Vec<Check> {
    if folders.is_empty() {
        return vec![Check::new("mcp", Level::Ok, "no known workspace to check")];
    }
    let mut checks: Vec<Check> = folders
        .iter()
        .map(|folder| {
            let text = read_file(&folder.join(".mcp.json"));
            mcp_config(folder, text.as_ref(), exe)
        })
        .collect();
    let good = checks.iter().filter(|c| c.level == Level::Ok).count();
    if good > 0 {
        checks.retain(|c| c.level != Level::Ok);
        checks.push(Check::new(
            "mcp",
            Level::Ok,
            format!("{good} workspace(s) start this binary with --mcp"),
        ));
    }
    checks
}

/// One workspace's `.mcp.json`: does its `teskad` server start a Teskad that
/// exists, with `--mcp`, and is it this binary (`exe`)?
pub(super) fn mcp_config(
    folder: &Path,
    file: Option<&Result<String, String>>,
    exe: &Path,
) -> Check {
    let name = format!("mcp {}", folder.display());
    let fix = "open the workspace in Teskad to rewrite it";
    let text = match file {
        None => {
            return Check::new(
                name,
                Level::Warn,
                format!(
                    "no .mcp.json: agents started there do not get Teskad's tools; {fix}, or use its MCP panel to install it"
                ),
            );
        }
        Some(Err(error)) => {
            return Check::new(
                name,
                Level::Fail,
                format!(".mcp.json cannot be read ({error}): check its permissions"),
            );
        }
        Some(Ok(text)) => text,
    };
    let root: Value = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(root) => root,
        Err(error) => {
            return Check::new(
                name,
                Level::Fail,
                format!(
                    ".mcp.json is not valid JSON ({error}): fix it by hand, your other servers are in it"
                ),
            );
        }
    };
    let servers = root.get("mcpServers");
    let Some(entry) = servers.and_then(|s| s.get("teskad")) else {
        let old = servers.and_then(|s| s.get("hangar")).is_some();
        let why = if old {
            "the server is still registered under its old name `hangar`"
        } else {
            "there is no `teskad` server in it"
        };
        return Check::new(name, Level::Warn, format!("{why}: {fix}"));
    };
    let Some(command) = entry.get("command").and_then(Value::as_str) else {
        return Check::new(
            name,
            Level::Fail,
            format!("the `teskad` server has no command: {fix}"),
        );
    };
    let program = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let stem = program
        .strip_suffix(".exe")
        .unwrap_or(program)
        .to_lowercase();
    if !stem.starts_with("teskad") {
        return Check::new(
            name,
            Level::Fail,
            format!("the `teskad` server runs {command}, which is not Teskad: {fix}"),
        );
    }
    let has_mcp = entry
        .get("args")
        .and_then(Value::as_array)
        .is_some_and(|args| args.iter().any(|arg| arg.as_str() == Some("--mcp")));
    if !has_mcp {
        return Check::new(
            name,
            Level::Fail,
            format!(
                "the `teskad` server runs {command} without --mcp, which would open the app instead of serving tools: {fix}"
            ),
        );
    }
    let Some(resolved) = resolve(command) else {
        return Check::new(
            name,
            Level::Fail,
            format!(
                "the `teskad` server points at {command}, which does not exist (moved or uninstalled): {fix}"
            ),
        );
    };
    if !same_file(&resolved, exe) {
        return Check::new(
            name,
            Level::Warn,
            format!(
                "the `teskad` server runs {command}, not this binary ({}): {fix} if that is not intended",
                exe.display()
            ),
        );
    }
    Check::new(name, Level::Ok, format!("runs {command} --mcp"))
}

/// A command as the agent CLI would find it: a path that is a file, or a bare
/// name found in PATH.
fn resolve(command: &str) -> Option<PathBuf> {
    let path = Path::new(command);
    if path.components().count() > 1 {
        return path.is_file().then(|| path.to_path_buf());
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .flat_map(|dir| [dir.join(command), dir.join(format!("{command}.exe"))])
        .find(|candidate| candidate.is_file())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// The app's endpoint file. No file is normal (the app is not running); a file
/// nobody answers on is what a crash leaves behind.
pub(super) fn endpoint_check(endpoint: Option<&Endpoint>, reachable: bool) -> Check {
    let name = "app endpoint";
    match endpoint {
        None => Check::new(
            name,
            Level::Ok,
            "the app is not running (no endpoint file): agents' tools need it running",
        ),
        Some(e) if reachable => Check::new(
            name,
            Level::Ok,
            format!("the app answers on port {} (pid {})", e.port, e.pid),
        ),
        Some(e) => Check::new(
            name,
            Level::Warn,
            format!(
                "the endpoint file names port {} (pid {}) but nothing answers: the app crashed or was killed; start Teskad again, or delete the file",
                e.port, e.pid
            ),
        ),
    }
}

/// The installed version, and the latest one when it is already known here.
pub(super) fn update(installed: &str, latest: Option<&str>) -> Check {
    let name = "version";
    match latest {
        Some(latest) if latest != installed => Check::new(
            name,
            Level::Warn,
            format!(
                "Teskad {installed} is installed, {latest} is out: update from the app's banner or the releases page"
            ),
        ),
        Some(_) => Check::new(name, Level::Ok, format!("Teskad {installed}, up to date")),
        None => Check::new(
            name,
            Level::Ok,
            format!(
                "Teskad {installed}; the latest version is not known locally (doctor makes no network request, the app checks by itself)"
            ),
        ),
    }
}
