use super::*;
use std::fs;

fn json(checks: &[Check]) -> String {
    serde_json::to_string(&Report::new(checks.to_vec())).unwrap()
}

/// A folder holding a fake `teskad` program, and the `.mcp.json` text that
/// would start it.
struct Project {
    dir: tempfile::TempDir,
    exe: PathBuf,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("teskad");
        fs::write(&exe, b"").unwrap();
        Self { dir, exe }
    }

    fn config(&self, entry: &str) -> Result<String, String> {
        Ok(format!(r#"{{"mcpServers":{{"teskad":{entry}}}}}"#))
    }

    fn check(&self, file: Option<&Result<String, String>>) -> Check {
        mcp_config(self.dir.path(), file, &self.exe)
    }
}

fn entry(command: &Path) -> String {
    format!(
        r#"{{"command":{},"args":["--mcp"]}}"#,
        serde_json::to_string(&command.display().to_string()).unwrap()
    )
}

#[test]
fn mcp_json_pointing_at_this_binary_is_ok() {
    let p = Project::new();
    let check = p.check(Some(&p.config(&entry(&p.exe))));
    assert_eq!(check.level, Level::Ok, "{check:?}");
}

#[test]
fn mcp_json_with_a_path_that_no_longer_exists_fails() {
    let p = Project::new();
    let gone = p.dir.path().join("old").join("teskad");
    let check = p.check(Some(&p.config(&entry(&gone))));
    assert_eq!(check.level, Level::Fail);
    assert!(check.message.contains("does not exist"), "{check:?}");
    assert!(check.message.contains("open the workspace in Teskad"));
}

#[test]
fn mcp_json_pointing_at_another_existing_binary_warns() {
    let p = Project::new();
    let other = p.dir.path().join("teskad-dev");
    fs::write(&other, b"").unwrap();
    let check = p.check(Some(&p.config(&entry(&other))));
    assert_eq!(check.level, Level::Warn, "{check:?}");
}

#[test]
fn absent_mcp_json_warns() {
    let p = Project::new();
    let check = p.check(None);
    assert_eq!(check.level, Level::Warn);
    assert!(check.message.contains("no .mcp.json"));
}

#[test]
fn mcp_json_without_the_mcp_flag_fails() {
    let p = Project::new();
    let command = serde_json::to_string(&p.exe.display().to_string()).unwrap();
    let file = p.config(&format!(r#"{{"command":{command}}}"#));
    let check = p.check(Some(&file));
    assert_eq!(check.level, Level::Fail);
    assert!(check.message.contains("--mcp"));
}

#[test]
fn mcp_json_running_another_program_fails() {
    let p = Project::new();
    let file = p.config(r#"{"command":"/opt/hangar-ai/bin/hangar-ai","args":["--mcp"]}"#);
    assert_eq!(p.check(Some(&file)).level, Level::Fail);
}

#[test]
fn mcp_json_that_is_not_json_or_unreadable_fails() {
    let p = Project::new();
    assert_eq!(p.check(Some(&Ok("{ nope".into()))).level, Level::Fail);
    assert_eq!(p.check(Some(&Err("denied".into()))).level, Level::Fail);
}

#[test]
fn mcp_json_without_a_teskad_server_warns_and_names_the_old_key() {
    let p = Project::new();
    let none = Ok(r#"{"mcpServers":{"other":{"command":"x"}}}"#.to_string());
    assert_eq!(p.check(Some(&none)).level, Level::Warn);
    let old = Ok(format!(
        r#"{{"mcpServers":{{"hangar":{}}}}}"#,
        entry(&p.exe)
    ));
    let check = p.check(Some(&old));
    assert_eq!(check.level, Level::Warn);
    assert!(check.message.contains("hangar"));
}

#[test]
fn good_workspaces_are_one_line_and_bad_ones_are_listed() {
    let good = Project::new();
    fs::write(
        good.dir.path().join(".mcp.json"),
        good.config(&entry(&good.exe)).unwrap(),
    )
    .unwrap();
    let bare = tempfile::tempdir().unwrap();
    let folders = vec![good.dir.path().to_path_buf(), bare.path().to_path_buf()];
    let checks = mcp_configs(&folders, &good.exe);
    assert_eq!(checks.len(), 2, "{checks:?}");
    assert_eq!(checks[0].level, Level::Warn);
    assert_eq!(checks[1].level, Level::Ok);
    assert_eq!(mcp_configs(&[], &good.exe)[0].level, Level::Ok);
}

fn endpoint() -> Endpoint {
    Endpoint {
        port: 4321,
        token: "secret-token".into(),
        pid: 99,
    }
}

#[test]
fn endpoint_present_and_answering_is_ok() {
    let check = endpoint_check(Some(&endpoint()), true);
    assert_eq!(check.level, Level::Ok);
    assert!(check.message.contains("4321"));
}

#[test]
fn stale_endpoint_warns_and_says_what_to_do() {
    let check = endpoint_check(Some(&endpoint()), false);
    assert_eq!(check.level, Level::Warn);
    assert!(check.message.contains("start Teskad again"));
}

#[test]
fn no_endpoint_means_the_app_is_not_running_and_is_not_an_error() {
    assert_eq!(endpoint_check(None, false).level, Level::Ok);
}

#[test]
fn the_endpoint_token_is_never_reported() {
    let line = format!("{:?}", endpoint_check(Some(&endpoint()), true));
    assert!(!line.contains("secret-token"));
}

#[test]
fn a_port_nobody_listens_on_does_not_answer() {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    assert!(answers(port));
    drop(listener);
    assert!(!answers(port));
}

fn found(on_path: bool) -> Option<Found> {
    Some(Found {
        path: "/bin/claude".into(),
        on_path,
        version: Some("2.1.3".into()),
    })
}

#[test]
fn agents_are_ok_warn_or_fail() {
    let both = agents(&[("Claude Code", found(true)), ("Codex", found(true))]);
    assert!(both.iter().all(|c| c.level == Level::Ok));
    assert!(both[0].message.contains("2.1.3"));

    let one = agents(&[("Claude Code", found(true)), ("Codex", None)]);
    assert_eq!(one[1].level, Level::Warn);

    let off_path = agents(&[("Claude Code", found(false)), ("Codex", found(true))]);
    assert_eq!(off_path[0].level, Level::Warn);
    assert!(off_path[0].message.contains("PATH"));

    let none = agents(&[("Claude Code", None), ("Codex", None)]);
    assert!(none.iter().all(|c| c.level == Level::Fail));
}

#[test]
fn version_is_the_last_word_that_starts_with_a_digit() {
    assert_eq!(
        parse_version("codex-cli 0.131.0").as_deref(),
        Some("0.131.0")
    );
    assert_eq!(
        parse_version("2.1.3 (Claude Code)").as_deref(),
        Some("2.1.3")
    );
    assert_eq!(parse_version("no number"), None);
}

#[test]
fn state_file_cases() {
    let level = |text: Option<Result<String, String>>| state_file(text.as_ref()).level;
    assert_eq!(level(None), Level::Ok);
    assert_eq!(level(Some(Ok(r#"{"workspaces":[]}"#.into()))), Level::Ok);
    assert_eq!(level(Some(Ok("{ broken".into()))), Level::Fail);
    assert_eq!(level(Some(Ok("[]".into()))), Level::Fail);
    assert_eq!(level(Some(Err("denied".into()))), Level::Fail);
}

#[test]
fn data_folder_cases() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(data_dir(Some(dir.path())).level, Level::Ok);
    assert_eq!(data_dir(Some(&dir.path().join("missing"))).level, Level::Ok);
    assert_eq!(data_dir(None).level, Level::Fail);
}

#[test]
fn workspace_folders_reads_roots_and_skips_missing_ones() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let state = serde_json::json!({"workspaces": [
        {"cwd": a.path(), "extraRoots": [b.path(), "/does/not/exist", "relative"]},
        {"cwd": a.path()},
    ]});
    let folders = workspace_folders(&state.to_string());
    assert_eq!(
        folders,
        vec![a.path().to_path_buf(), b.path().to_path_buf()]
    );
    assert!(workspace_folders("garbage").is_empty());
}

#[test]
fn update_line_never_needs_the_network() {
    assert_eq!(update("1.0.0", None).level, Level::Ok);
    assert_eq!(update("1.0.0", Some("1.0.0")).level, Level::Ok);
    let behind = update("1.0.0", Some("1.1.0"));
    assert_eq!(behind.level, Level::Warn);
    assert!(behind.message.contains("1.1.0"));
}

#[test]
fn the_report_fails_only_on_a_fail_and_json_carries_the_levels() {
    let warn = Check::new("a", Level::Warn, "w");
    let fail = Check::new("b", Level::Fail, "f");
    assert!(Report::new(vec![warn.clone()]).ok);
    assert!(!Report::new(vec![warn.clone(), fail.clone()]).ok);
    let out = json(&[warn, fail]);
    assert!(out.contains(r#""ok":false"#), "{out}");
    assert!(out.contains(r#""level":"fail""#), "{out}");
    let text = Report::new(vec![Check::new("x", Level::Ok, "fine")]).text();
    assert!(text.starts_with("[ok]"), "{text}");
    assert!(text.contains("1 ok, 0 warn, 0 fail"), "{text}");
}
