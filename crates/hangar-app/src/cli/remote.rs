//! Commands that drive the running app from a shell: `workspaces`, `panes`,
//! `send`, `board`. They look like `teskad-node`'s (hangar-node `cli.rs`), and
//! they ask the app over its local HTTP API, so no window opens.
//!
//! # Who is calling
//!
//! The port and the token come from the endpoint file
//! (`hangar_core::endpoint::read`), which holds the *outside* token
//! (`Caller::Outside`): a process Teskad did not start, and never a pane. The
//! environment of a pane (`TESKAD_API_TOKEN`, `TESKAD_BRIDGE_TOKEN`) is
//! deliberately not read, unlike the MCP proxy's `Api::connect`: an agent that
//! runs `teskad send` from its own pane would otherwise speak as that pane. The
//! proxy's client is private to `hangar-core`, and `hangar-app` has no HTTP
//! library of its own, so this is the same small `std` client as
//! `teskad-node`'s `call`.
//!
//! # What goes through
//!
//! - `workspaces` and `panes` read `workspace_list` and `pane_list` from the
//!   control route; `board` reads `GET /api/board`.
//! - `send` is `pane_send` with the text exactly as typed on the command line,
//!   followed by Enter, as `teskad-node send`. Nothing destructive is offered:
//!   no task deletion, no pane closing.
//! - The control route is the agents' one, so it is refused while *Pane
//!   control* is off in the settings; the app's own words for it are printed.
//!
//! Names are resolved here, not by the app, so that an ambiguous one is an
//! error that lists the candidates instead of a silent first match.

use std::io::{Read, Write};
use std::process::ExitCode;
use std::time::Duration;

use clap::Args;
use serde_json::{Value, json};

pub(super) const NOT_RUNNING: &str = "Teskad is not running: start it, then try again";

/// The board's columns, in order, as `hangar_core::board::COLUMNS`.
const COLUMNS: [&str; 4] = ["todo", "doing", "review", "done"];

#[derive(Args, Debug)]
pub(crate) struct WorkspacesArgs {
    /// Print JSON instead of a table
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub(crate) struct PanesArgs {
    /// Only this workspace (name, id or folder); every workspace otherwise
    #[arg(long, value_name = "NAME|ID|FOLDER")]
    workspace: Option<String>,
    /// Print JSON instead of a table
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub(crate) struct SendArgs {
    /// The pane to type into (name or id)
    pane: String,
    /// What to type; Enter is pressed after it
    #[arg(required = true, num_args = 1..)]
    text: Vec<String>,
}

#[derive(Args, Debug)]
pub(crate) struct BoardArgs {
    /// The workspace (name, id or folder); the one of the current folder by default
    #[arg(long, value_name = "NAME|ID|FOLDER")]
    workspace: Option<String>,
    /// Only this column
    #[arg(long, value_parser = COLUMNS)]
    column: Option<String>,
    /// Print JSON instead of a table
    #[arg(long)]
    json: bool,
}

pub(super) fn workspaces(args: WorkspacesArgs) -> ExitCode {
    finish(workspaces_text(args.json))
}

pub(super) fn panes(args: PanesArgs) -> ExitCode {
    finish(panes_text(args))
}

pub(super) fn send(args: SendArgs) -> ExitCode {
    finish(send_text(args))
}

pub(super) fn board(args: BoardArgs) -> ExitCode {
    finish(board_text(args))
}

/// What a command prints on stdout, or why it failed (stderr, exit code 1).
pub(super) fn finish(outcome: Result<String, String>) -> ExitCode {
    match outcome {
        Ok(text) => {
            // A closed pipe (`| head`) is not worth a panic.
            let _ = writeln!(std::io::stdout(), "{text}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("teskad: {message}");
            ExitCode::FAILURE
        }
    }
}

fn workspaces_text(json: bool) -> Result<String, String> {
    let app = App::connect()?;
    let tree = app.tree(None)?;
    Ok(if json {
        pretty(&tree_json(&tree))
    } else {
        workspaces_table(&tree)
    })
}

fn panes_text(args: PanesArgs) -> Result<String, String> {
    let app = App::connect()?;
    let listed = app.workspaces()?;
    let wanted = match &args.workspace {
        Some(name) => Some(resolve_workspace(&listed, name)?.id.clone()),
        None => None,
    };
    let tree = app.tree(wanted.as_deref())?;
    Ok(if args.json {
        let panes: Vec<Value> = tree
            .iter()
            .flat_map(|(ws, panes)| {
                panes.iter().map(|pane| {
                    let mut entry = pane_json(pane);
                    entry["workspace"] = json!({ "id": ws.id, "name": ws.name });
                    entry
                })
            })
            .collect();
        pretty(&json!({ "panes": panes }))
    } else {
        panes_table(&tree)
    })
}

fn send_text(args: SendArgs) -> Result<String, String> {
    let text = args.text.join(" ");
    if text.trim().is_empty() {
        return Err("nothing to send: give some text".into());
    }
    let app = App::connect()?;
    let tree = app.tree(None)?;
    let (ws, pane) = resolve_pane(&tree, &args.pane)?;
    app.control(
        "pane_send",
        json!({ "pane": pane.id, "workspace": ws.id, "text": text }),
    )?;
    Ok(format!("Sent to {} ({}).", pane.name, ws.name))
}

fn board_text(args: BoardArgs) -> Result<String, String> {
    let app = App::connect()?;
    let listed = app.workspaces()?;
    let ws = match &args.workspace {
        Some(name) => resolve_workspace(&listed, name)?,
        None => {
            let here = std::env::current_dir().map_err(|err| format!("current folder: {err}"))?;
            workspace_of_folder(&listed, &here.to_string_lossy()).ok_or_else(|| {
                format!(
                    "no workspace of Teskad contains {}: name one with --workspace. {}",
                    here.display(),
                    known_workspaces(&listed)
                )
            })?
        }
    };
    let board = app.get(&format!("/api/board?cwd={}", encode(&ws.cwd)))?;
    let tasks: Vec<Value> = board["tasks"].as_array().cloned().unwrap_or_default();
    let tasks = in_column(tasks, args.column.as_deref());
    Ok(if args.json {
        pretty(&json!({
            "workspace": { "id": ws.id, "name": ws.name, "cwd": ws.cwd },
            "tasks": tasks,
        }))
    } else {
        board_table(ws, &tasks, args.column.as_deref())
    })
}

// ---------------------------------------------------------------------------
// The app
// ---------------------------------------------------------------------------

pub(super) struct App {
    port: u16,
    token: String,
}

impl App {
    /// Reads the endpoint file. No file is an app that is not running; a file
    /// left by one that crashed shows as a refused connection, later.
    pub(super) fn connect() -> Result<Self, String> {
        let endpoint = hangar_core::endpoint::read().ok_or(NOT_RUNNING)?;
        Ok(App {
            port: endpoint.port,
            token: endpoint.token,
        })
    }

    pub(super) fn get(&self, path: &str) -> Result<Value, String> {
        self.request("GET", path, None)
    }

    pub(super) fn control(&self, op: &str, args: Value) -> Result<Value, String> {
        self.request("POST", &format!("/api/control/{op}"), Some(args))
    }

    pub(super) fn workspaces(&self) -> Result<Vec<Workspace>, String> {
        let listed = self.control("workspace_list", json!({}))?;
        Ok(parse_workspaces(&listed))
    }

    /// Every workspace (or the one `only` names) with its panes.
    fn tree(&self, only: Option<&str>) -> Result<Tree, String> {
        let mut tree = Vec::new();
        for ws in self.workspaces()? {
            if only.is_some_and(|id| id != ws.id) {
                continue;
            }
            let answer = self.control("pane_list", json!({ "workspace": ws.id }))?;
            let panes = parse_panes(&answer);
            tree.push((ws, panes));
        }
        Ok(tree)
    }

    pub(super) fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let mut socket = std::net::TcpStream::connect(("127.0.0.1", self.port))
            .map_err(|_| NOT_RUNNING.to_string())?;
        // `pane_send` to a workspace that has to wake up can take a while.
        let limit = Some(Duration::from_secs(60));
        socket
            .set_read_timeout(limit)
            .and_then(|()| socket.set_write_timeout(limit))
            .map_err(|err| err.to_string())?;
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        write!(
            socket,
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.token,
            body.len()
        )
        .map_err(|err| format!("Teskad does not answer: {err}"))?;
        let mut raw = Vec::new();
        socket
            .read_to_end(&mut raw)
            .map_err(|err| format!("Teskad does not answer: {err}"))?;
        let (status, body) = parse_response(&String::from_utf8_lossy(&raw))?;
        answer_of(status, &body)
    }
}

/// The status and body of an HTTP/1.1 answer read to its end.
fn parse_response(raw: &str) -> Result<(u16, String), String> {
    let (head, rest) = raw
        .split_once("\r\n\r\n")
        .ok_or("Teskad's answer was cut short")?;
    let status = head
        .get(9..12)
        .and_then(|code| code.parse().ok())
        .ok_or("Teskad's answer has no status")?;
    let chunked = head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked");
    Ok((status, if chunked { dechunk(rest) } else { rest.into() }))
}

fn dechunk(mut rest: &str) -> String {
    let mut out = String::new();
    while let Some((size, after)) = rest.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if size == 0 || after.len() < size || !after.is_char_boundary(size) {
            break;
        }
        out.push_str(&after[..size]);
        rest = after[size..].trim_start_matches("\r\n");
    }
    out
}

/// The JSON of a success, or the app's refusal in its own words.
fn answer_of(status: u16, body: &str) -> Result<Value, String> {
    let json: Option<Value> = serde_json::from_str(body).ok();
    if (200..300).contains(&status) {
        return json.ok_or_else(|| "Teskad's answer is not JSON".to_string());
    }
    let words = json
        .as_ref()
        .and_then(|json| json["error"].as_str())
        .map(str::to_string)
        .or_else(|| Some(body.trim().to_string()).filter(|text| !text.is_empty()));
    Err(match (status, words) {
        (401, _) => "Teskad refused the token: it was restarted, try again".into(),
        (_, Some(words)) => words,
        (status, None) => format!("Teskad answered {status}"),
    })
}

/// Percent-encoding of a query value, as the MCP proxy's `urlencode`.
pub(super) fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// What the app says, read
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Workspace {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) cwd: String,
    active: bool,
    open: bool,
    asleep: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Pane {
    id: String,
    name: String,
    agent: String,
    cwd: String,
    running: bool,
    /// working, waiting, yours, idle: when the app can tell.
    activity: Option<String>,
}

/// Each workspace with its panes, in the app's order.
type Tree = Vec<(Workspace, Vec<Pane>)>;

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn parse_workspaces(listed: &Value) -> Vec<Workspace> {
    listed["workspaces"]
        .as_array()
        .map(|all| {
            all.iter()
                .map(|ws| Workspace {
                    id: text(&ws["id"]),
                    name: text(&ws["name"]),
                    cwd: text(&ws["cwd"]),
                    active: ws["active"].as_bool().unwrap_or(false),
                    open: ws["open"].as_bool().unwrap_or(false),
                    asleep: ws["asleep"].as_bool().unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_panes(answer: &Value) -> Vec<Pane> {
    answer["panes"]
        .as_array()
        .map(|all| {
            all.iter()
                .map(|pane| Pane {
                    id: text(&pane["id"]),
                    name: text(&pane["name"]),
                    agent: text(&pane["agent"]),
                    cwd: text(&pane["cwd"]),
                    running: pane["running"].as_bool().unwrap_or(false),
                    activity: pane["activity"].as_str().map(str::to_string),
                })
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

/// A path made comparable: separators unified, no trailing one, case kept on
/// Unix and folded on Windows, where folders are not case-sensitive.
fn comparable(path: &str) -> String {
    let unified = path.replace('\\', "/");
    let trimmed = unified.trim_end_matches('/');
    let trimmed = if trimmed.is_empty() { "/" } else { trimmed };
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}

pub(super) fn known_workspaces(listed: &[Workspace]) -> String {
    if listed.is_empty() {
        return "No workspace is open in Teskad.".into();
    }
    let names: Vec<String> = listed.iter().map(|ws| format!("\"{}\"", ws.name)).collect();
    format!("Workspaces: {}.", names.join(", "))
}

/// The workspace a person means by `wanted`: its id, its name (case ignored),
/// or its folder, in that order. Two workspaces with one name are an error
/// that gives their ids, never a first match.
pub(super) fn resolve_workspace<'a>(
    listed: &'a [Workspace],
    wanted: &str,
) -> Result<&'a Workspace, String> {
    let wanted = wanted.trim();
    if let Some(ws) = listed.iter().find(|ws| ws.id == wanted) {
        return Ok(ws);
    }
    let by_name: Vec<&Workspace> = listed
        .iter()
        .filter(|ws| ws.name.eq_ignore_ascii_case(wanted))
        .collect();
    match by_name.as_slice() {
        [only] => return Ok(only),
        [] => {}
        several => {
            let ids: Vec<String> = several
                .iter()
                .map(|ws| format!("{} ({})", ws.id, ws.cwd))
                .collect();
            return Err(format!(
                "several workspaces are called \"{wanted}\": use an id or a folder. {}",
                ids.join(", ")
            ));
        }
    }
    // A folder, as typed or as the shell would resolve it.
    let typed = comparable(wanted);
    let resolved = std::fs::canonicalize(wanted)
        .ok()
        .map(|path| comparable(&path.to_string_lossy()));
    if let Some(ws) = listed.iter().find(|ws| {
        let cwd = comparable(&ws.cwd);
        cwd == typed || Some(&cwd) == resolved.as_ref()
    }) {
        return Ok(ws);
    }
    Err(format!(
        "no workspace \"{wanted}\". {}",
        known_workspaces(listed)
    ))
}

/// The workspace whose folder holds `folder`: the deepest one when they nest.
pub(super) fn workspace_of_folder<'a>(
    listed: &'a [Workspace],
    folder: &str,
) -> Option<&'a Workspace> {
    let here = comparable(folder);
    listed
        .iter()
        .filter(|ws| {
            let root = comparable(&ws.cwd);
            here == root || here.starts_with(&format!("{}/", root.trim_end_matches('/')))
        })
        .max_by_key(|ws| comparable(&ws.cwd).len())
}

/// The pane a person means by `wanted`, in whichever workspace it is: its id,
/// or its name (case ignored). Unknown and ambiguous are errors that name the
/// candidates.
fn resolve_pane<'a>(tree: &'a Tree, wanted: &str) -> Result<(&'a Workspace, &'a Pane), String> {
    let wanted = wanted.trim();
    let all = || {
        tree.iter()
            .flat_map(|(ws, panes)| panes.iter().map(move |pane| (ws, pane)))
    };
    if let Some(found) = all().find(|(_, pane)| pane.id == wanted) {
        return Ok(found);
    }
    let named: Vec<_> = all()
        .filter(|(_, pane)| pane.name.eq_ignore_ascii_case(wanted))
        .collect();
    match named.as_slice() {
        [only] => Ok(*only),
        [] => {
            let names: Vec<String> = all()
                .map(|(_, pane)| format!("\"{}\"", pane.name))
                .collect();
            Err(if names.is_empty() {
                format!("no pane \"{wanted}\": no pane is open in Teskad")
            } else {
                format!("no pane \"{wanted}\". Panes: {}.", names.join(", "))
            })
        }
        several => {
            let places: Vec<String> = several
                .iter()
                .map(|(ws, pane)| format!("{} in \"{}\"", pane.id, ws.name))
                .collect();
            Err(format!(
                "several panes are called \"{wanted}\": use an id. {}",
                places.join(", ")
            ))
        }
    }
}

fn in_column(tasks: Vec<Value>, column: Option<&str>) -> Vec<Value> {
    match column {
        Some(column) => tasks
            .into_iter()
            .filter(|task| task["column"].as_str() == Some(column))
            .collect(),
        None => tasks,
    }
}

// ---------------------------------------------------------------------------
// What is printed
// ---------------------------------------------------------------------------

pub(super) fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn pane_json(pane: &Pane) -> Value {
    json!({
        "id": pane.id,
        "name": pane.name,
        "agent": pane.agent,
        "cwd": pane.cwd,
        "running": pane.running,
        "activity": pane.activity,
    })
}

/// The `--json` of `workspaces`: `{ "workspaces": [{ id, name, cwd, active,
/// open, asleep, panes: [{ id, name, agent, cwd, running, activity }] }] }`.
fn tree_json(tree: &Tree) -> Value {
    let workspaces: Vec<Value> = tree
        .iter()
        .map(|(ws, panes)| {
            json!({
                "id": ws.id,
                "name": ws.name,
                "cwd": ws.cwd,
                "active": ws.active,
                "open": ws.open,
                "asleep": ws.asleep,
                "panes": panes.iter().map(pane_json).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "workspaces": workspaces })
}

/// What a pane is doing, in a word: its activity, else whether it runs.
fn doing(ws: &Workspace, pane: &Pane) -> String {
    match (&pane.activity, pane.running) {
        (Some(activity), _) => activity.clone(),
        (None, true) => "running".into(),
        (None, false) if ws.asleep => "asleep".into(),
        (None, false) => "stopped".into(),
    }
}

fn state_of(ws: &Workspace) -> &'static str {
    if ws.asleep {
        "asleep"
    } else if ws.open {
        "open"
    } else {
        "closed"
    }
}

fn workspaces_table(tree: &Tree) -> String {
    if tree.is_empty() {
        return "No workspace is open in Teskad.".into();
    }
    let mut out = Vec::new();
    for (ws, panes) in tree {
        out.push(format!(
            "{}  {}{}  {}  [{}]",
            ws.id,
            ws.name,
            if ws.active { " *" } else { "" },
            ws.cwd,
            state_of(ws)
        ));
        for pane in panes {
            out.push(format!(
                "    {}  {} ({})  {}",
                pane.id,
                pane.name,
                pane.agent,
                doing(ws, pane)
            ));
        }
    }
    out.join("\n")
}

/// Columns padded to the widest cell; the last one is left as it is.
fn aligned(rows: &[Vec<String>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|at| {
            rows.iter()
                .filter_map(|row| row.get(at))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    rows.iter()
        .map(|row| {
            let last = row.len().saturating_sub(1);
            row.iter()
                .enumerate()
                .map(|(at, cell)| {
                    if at == last {
                        cell.clone()
                    } else {
                        let pad = widths[at].saturating_sub(cell.chars().count());
                        format!("{cell}{}  ", " ".repeat(pad))
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn panes_table(tree: &Tree) -> String {
    let mut rows = vec![vec![
        "PANE".to_string(),
        "NAME".into(),
        "AGENT".into(),
        "WORKSPACE".into(),
        "DOING".into(),
    ]];
    for (ws, panes) in tree {
        for pane in panes {
            rows.push(vec![
                pane.id.clone(),
                pane.name.clone(),
                pane.agent.clone(),
                ws.name.clone(),
                doing(ws, pane),
            ]);
        }
    }
    if rows.len() == 1 {
        return "No pane is open in Teskad.".into();
    }
    aligned(&rows)
}

fn board_table(ws: &Workspace, tasks: &[Value], only: Option<&str>) -> String {
    let mut out = vec![format!("{}  {}", ws.name, ws.cwd)];
    let shown: Vec<&str> = only.map_or_else(|| COLUMNS.to_vec(), |column| vec![column]);
    for column in shown {
        let mut here: Vec<&Value> = tasks
            .iter()
            .filter(|task| task["column"].as_str() == Some(column))
            .collect();
        here.sort_by(|a, b| {
            a["order"]
                .as_f64()
                .partial_cmp(&b["order"].as_f64())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out.push(String::new());
        out.push(format!("{} ({})", column.to_uppercase(), here.len()));
        for task in here {
            out.push(format!("  {}", task_line(task)));
        }
    }
    out.join("\n")
}

/// `3366256b  P2  Title — Luna, 40% — blocked: waiting for the release`
fn task_line(task: &Value) -> String {
    let id: String = text(&task["id"]).chars().take(8).collect();
    let mut line = format!(
        "{id}  P{}  {}",
        task["priority"].as_u64().unwrap_or(0),
        text(&task["title"])
    );
    let mut notes = Vec::new();
    if let Some(who) = task["assignee"].as_str().filter(|who| !who.is_empty()) {
        notes.push(who.to_string());
    }
    if let Some(percent) = task["progress"]["percent"].as_u64() {
        notes.push(format!("{percent}%"));
    }
    if let Some(reason) = task["blocked"]["reason"].as_str() {
        notes.push(format!("blocked: {reason}"));
    }
    if !notes.is_empty() {
        line.push_str(&format!(" — {}", notes.join(", ")));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(id: &str, name: &str, cwd: &str) -> Workspace {
        Workspace {
            id: id.into(),
            name: name.into(),
            cwd: cwd.into(),
            active: false,
            open: true,
            asleep: false,
        }
    }

    fn pane(id: &str, name: &str, activity: Option<&str>) -> Pane {
        Pane {
            id: id.into(),
            name: name.into(),
            agent: "claude".into(),
            cwd: "/w".into(),
            running: true,
            activity: activity.map(str::to_string),
        }
    }

    fn tree() -> Tree {
        vec![
            (
                ws("w-1", "teskad", "/home/m/teskad"),
                vec![
                    pane("p-1", "Nora", Some("working")),
                    pane("p-2", "Luna", None),
                ],
            ),
            (
                ws("w-2", "site", "/home/m/site"),
                vec![pane("p-3", "Ava", Some("idle"))],
            ),
        ]
    }

    fn listed() -> Vec<Workspace> {
        tree().into_iter().map(|(ws, _)| ws).collect()
    }

    #[test]
    fn a_workspace_is_found_by_id_name_or_folder() {
        let listed = listed();
        assert_eq!(resolve_workspace(&listed, "w-2").unwrap().name, "site");
        assert_eq!(resolve_workspace(&listed, "TESKAD").unwrap().id, "w-1");
        assert_eq!(
            resolve_workspace(&listed, "/home/m/site/").unwrap().id,
            "w-2"
        );
    }

    #[test]
    fn an_unknown_workspace_lists_the_known_ones() {
        let error = resolve_workspace(&listed(), "nope").unwrap_err();
        assert!(error.contains("no workspace \"nope\""), "{error}");
        assert!(error.contains("\"teskad\", \"site\""), "{error}");
    }

    #[test]
    fn two_workspaces_with_one_name_are_ambiguous() {
        let mut listed = listed();
        listed.push(ws("w-3", "Site", "/elsewhere"));
        let error = resolve_workspace(&listed, "site").unwrap_err();
        assert!(error.contains("several workspaces"), "{error}");
        assert!(error.contains("w-2") && error.contains("w-3"), "{error}");
        // The id still goes through.
        assert_eq!(resolve_workspace(&listed, "w-3").unwrap().cwd, "/elsewhere");
    }

    #[test]
    fn the_current_folder_finds_the_deepest_workspace_holding_it() {
        let mut listed = listed();
        listed.push(ws("w-4", "inner", "/home/m/teskad/crates"));
        let at = |folder| workspace_of_folder(&listed, folder).map(|ws| ws.id.as_str());
        assert_eq!(at("/home/m/teskad"), Some("w-1"));
        assert_eq!(at("/home/m/teskad/docs"), Some("w-1"));
        assert_eq!(at("/home/m/teskad/crates/hangar-app"), Some("w-4"));
        // A sibling that shares a prefix is not inside.
        assert_eq!(at("/home/m/teskad-worktrees/x"), None);
        assert_eq!(at("/tmp"), None);
    }

    #[test]
    fn a_pane_is_found_by_id_or_name_in_any_workspace() {
        let tree = tree();
        let (w, p) = resolve_pane(&tree, "ava").unwrap();
        assert_eq!((w.id.as_str(), p.id.as_str()), ("w-2", "p-3"));
        assert_eq!(resolve_pane(&tree, "p-1").unwrap().1.name, "Nora");
    }

    #[test]
    fn an_unknown_pane_lists_the_panes() {
        let error = resolve_pane(&tree(), "Zed").unwrap_err();
        assert!(error.contains("no pane \"Zed\""), "{error}");
        assert!(error.contains("\"Nora\", \"Luna\", \"Ava\""), "{error}");
        let none: Tree = Vec::new();
        assert!(
            resolve_pane(&none, "Zed")
                .unwrap_err()
                .contains("no pane is open")
        );
    }

    #[test]
    fn two_panes_with_one_name_are_ambiguous_and_nothing_is_picked() {
        let mut tree = tree();
        tree[1].1.push(pane("p-9", "luna", None));
        let error = resolve_pane(&tree, "Luna").unwrap_err();
        assert!(error.contains("several panes"), "{error}");
        assert!(error.contains("p-2 in \"teskad\""), "{error}");
        assert!(error.contains("p-9 in \"site\""), "{error}");
        assert_eq!(resolve_pane(&tree, "p-9").unwrap().1.id, "p-9");
    }

    #[test]
    fn workspaces_are_printed_with_their_panes_and_what_they_do() {
        let mut tree = tree();
        tree[0].0.active = true;
        tree[1].0.open = false;
        tree[1].0.asleep = true;
        tree[1].1[0].running = false;
        tree[1].1[0].activity = None;
        let out = workspaces_table(&tree);
        assert_eq!(
            out,
            "w-1  teskad *  /home/m/teskad  [open]\n\
             \x20   p-1  Nora (claude)  working\n\
             \x20   p-2  Luna (claude)  running\n\
             w-2  site  /home/m/site  [asleep]\n\
             \x20   p-3  Ava (claude)  asleep"
        );
        assert_eq!(
            workspaces_table(&Vec::new()),
            "No workspace is open in Teskad."
        );
    }

    #[test]
    fn panes_are_aligned_in_a_table() {
        let out = panes_table(&tree());
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "PANE  NAME  AGENT   WORKSPACE  DOING");
        assert_eq!(lines[1], "p-1   Nora  claude  teskad     working");
        assert_eq!(lines[3], "p-3   Ava   claude  site       idle");
        assert_eq!(panes_table(&Vec::new()), "No pane is open in Teskad.");
    }

    #[test]
    fn the_json_of_workspaces_is_stable() {
        let json = tree_json(&tree());
        assert_eq!(json["workspaces"][0]["id"], "w-1");
        assert_eq!(
            json["workspaces"][0]["panes"][0],
            json!({
                "id": "p-1", "name": "Nora", "agent": "claude", "cwd": "/w",
                "running": true, "activity": "working"
            })
        );
        assert_eq!(json["workspaces"][0]["panes"][1]["activity"], Value::Null);
        let keys: Vec<&String> = json["workspaces"][1].as_object().unwrap().keys().collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(
            sorted,
            ["active", "asleep", "cwd", "id", "name", "open", "panes"]
        );
    }

    fn task(id: &str, column: &str, order: f64) -> Value {
        json!({ "id": id, "title": format!("task {id}"), "column": column,
                "priority": 2, "order": order })
    }

    #[test]
    fn the_board_is_printed_by_column_in_order() {
        let mut working = task("3366256b-a74b", "doing", 1.0);
        working["assignee"] = json!("Luna");
        working["progress"] = json!({ "percent": 40 });
        let mut blocked = task("bbbbbbbb-1", "todo", 2.0);
        blocked["blocked"] = json!({ "reason": "waiting for the release" });
        let tasks = vec![blocked, task("aaaaaaaa-1", "todo", 1.0), working];
        let out = board_table(&ws("w-1", "teskad", "/home/m/teskad"), &tasks, None);
        assert_eq!(
            out,
            "teskad  /home/m/teskad\n\
             \n\
             TODO (2)\n\
             \x20 aaaaaaaa  P2  task aaaaaaaa-1\n\
             \x20 bbbbbbbb  P2  task bbbbbbbb-1 — blocked: waiting for the release\n\
             \n\
             DOING (1)\n\
             \x20 3366256b  P2  task 3366256b-a74b — Luna, 40%\n\
             \n\
             REVIEW (0)\n\
             \n\
             DONE (0)"
        );
    }

    #[test]
    fn a_column_filter_keeps_only_that_column() {
        let tasks = vec![task("a", "todo", 1.0), task("b", "done", 1.0)];
        let kept = in_column(tasks.clone(), Some("done"));
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["id"], "b");
        assert_eq!(in_column(tasks, None).len(), 2);
        let out = board_table(&ws("w", "n", "/c"), &kept, Some("done"));
        assert!(out.contains("DONE (1)") && !out.contains("TODO"), "{out}");
    }

    #[test]
    fn the_declared_columns_are_the_boards() {
        assert_eq!(COLUMNS, hangar_core::board::COLUMNS);
    }

    #[test]
    fn the_app_answers_are_read_by_status() {
        assert_eq!(answer_of(200, "{\"a\":1}").unwrap()["a"], 1);
        assert_eq!(
            answer_of(400, "{\"error\":\"No pane \\\"x\\\".\"}").unwrap_err(),
            "No pane \"x\"."
        );
        assert!(answer_of(401, "").unwrap_err().contains("token"));
        assert_eq!(answer_of(500, "boom").unwrap_err(), "boom");
        assert_eq!(answer_of(502, "").unwrap_err(), "Teskad answered 502");
        assert!(answer_of(200, "not json").is_err());
    }

    #[test]
    fn an_http_answer_is_split_and_dechunked() {
        let plain = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}";
        assert_eq!(parse_response(plain).unwrap(), (200, "{}".to_string()));
        let chunked = "HTTP/1.1 400 Bad Request\r\nTransfer-Encoding: chunked\r\n\r\n\
                       5\r\n{\"a\":\r\n3\r\n1}\n\r\n0\r\n\r\n";
        assert_eq!(
            parse_response(chunked).unwrap(),
            (400, "{\"a\":1}\n".into())
        );
        assert!(parse_response("HTTP/1.1 200").is_err());
    }

    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(encode("/home/m/my dir"), "%2Fhome%2Fm%2Fmy%20dir");
    }

    #[test]
    fn the_app_that_is_not_running_is_named() {
        // Nothing listens on port 1: the same message as with no endpoint file.
        let app = App {
            port: 1,
            token: String::new(),
        };
        let error = app.get("/api/board").unwrap_err();
        assert_eq!(error, NOT_RUNNING);
        assert!(error.starts_with("Teskad is not running"));
    }

    #[test]
    fn a_failure_is_reported_on_stderr_with_a_failing_code() {
        assert_eq!(
            format!("{:?}", finish(Err(NOT_RUNNING.into()))),
            format!("{:?}", ExitCode::FAILURE)
        );
    }
}
