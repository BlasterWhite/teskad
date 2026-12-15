//! The `teskad` command line: parsed once, here, and handed to `main` as an
//! [`Action`].
//!
//! The whole surface is declared in this file so the next tickets only fill
//! their own module: `cli/remote.rs` (`workspaces`, `panes`, `send`, `board`),
//! `cli/doctor.rs`, `cli/worktrees.rs`, `cli/completions.rs`, and the `<folder>` of CLI 2/4 in
//! `cli/open.rs`. Each of those owns its `Args` struct, so adding a flag is
//! done there and never touches this file, `main.rs` or `Cargo.toml`.
//!
//! Why clap (derive) and not lexopt or pico-args: the command is about to get
//! subcommands, shell completions and a man page, and `clap_complete` and
//! `clap_mangen` build both from the declaration below. Hand-rolling that on a
//! lighter parser costs more than clap does; the default features that add size
//! (colours, suggestions, env, wrap_help) are off in the workspace manifest.
//!
//! # What the app received before, and what happens now
//!
//! Until this parser, `main` looked for `--mcp` anywhere in argv and ignored
//! every other argument. Inventory of who passes arguments to `teskad`:
//!
//! - `--mcp`: the `.mcp.json` of every project, an agent CLI starts it. Kept
//!   exactly, and it is the first thing `main` dispatches on.
//! - The updater (`hangar-update`, `updater.rs`) relaunches with the arguments
//!   the app was started with (`args_os().skip(1)`). That is whatever this
//!   parser accepted when the app started, so it round-trips by construction.
//!   On macOS it goes through `open -n <bundle> --args …`, which adds nothing.
//! - `-- <mode> …`: nothing in the product runs `teskad -- <mode>`.
//!   `hangar-core/src/kits/commands.rs` only does it to its own test binary
//!   (`current_exe()` of the test, not of `teskad`). Still accepted: anything
//!   after a lone `--` is kept as is, ignored, and the app opens, as it did.
//! - `-psn_<n>_<n>`: the process serial number old macOS Finder versions append
//!   when launching a bundle. The app ignored it; it is still dropped before
//!   parsing, or double-clicking the app would fail with an unknown argument.
//! - Anything else (a typo, an old flag): it used to be swallowed and the app
//!   opened. Decision: it is now an error, exit code 2, no window. A typo such
//!   as `teskad --mpc` silently opening the GUI instead of the MCP server was
//!   the failure that made the change worth doing, and no caller in this
//!   repository passes anything else.

mod completions;
mod console;
mod doctor;
mod open;
mod remote;
mod worktrees;

use std::ffi::OsString;
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand};

/// Terminal multiplexer for Claude Code, with a shared task board.
#[derive(Parser, Debug)]
#[command(
    name = "teskad",
    version,
    about,
    // `teskad help` is not a thing here: `--help` is.
    disable_help_subcommand = true,
    // `teskad <folder>` and `teskad <command>` are two different forms.
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
pub(crate) struct Cli {
    /// Run as a stdio MCP server for agent CLIs (what `.mcp.json` calls)
    #[arg(long)]
    mcp: bool,

    /// Open this folder as a workspace, made if it has none (`.` is the
    /// current folder). A running Teskad brings it forward and this command
    /// returns at once.
    #[arg(value_name = "FOLDER")]
    folder: Option<std::path::PathBuf>,

    /// Name of the workspace, when it is made (the folder's name by default)
    #[arg(long, requires = "folder")]
    name: Option<String>,

    /// Make the workspace with a shell rather than an orchestrator
    #[arg(long, requires = "folder")]
    no_orchestrator: bool,

    /// Everything after `--`: ignored, kept for the programs that relaunch
    /// the app with `-- <mode> …`
    #[arg(last = true, hide = true)]
    passthrough: Vec<OsString>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Command {
    /// List the workspaces of the running app
    Workspaces(remote::WorkspacesArgs),
    /// List the panes of the running app
    Panes(remote::PanesArgs),
    /// Type text into a pane of the running app
    Send(remote::SendArgs),
    /// Show the task board of the running app
    Board(remote::BoardArgs),
    /// List the git worktrees of a workspace, or clean them up
    Worktrees(worktrees::Args),
    /// Check this installation and report what is wrong
    Doctor(doctor::Args),
    /// Print a shell completion script
    Completions(completions::Args),
}

/// What `main` does once the arguments are read.
#[derive(Debug, PartialEq)]
pub(crate) enum Action {
    /// `--mcp`: the stdio MCP server. No dev guard, no migration, nothing on stdout.
    Mcp,
    /// No argument (or only what is ignored): open the app.
    OpenApp,
    /// A command with its own exit code.
    Run(RunKind),
}

#[derive(Debug)]
pub(crate) enum RunKind {
    Folder(open::Folder),
    Command(Command),
}

impl PartialEq for RunKind {
    fn eq(&self, other: &Self) -> bool {
        format!("{self:?}") == format!("{other:?}")
    }
}

/// Reads the process's arguments. `--help`, `--version` and a usage error end
/// the process here (stdout for the first two, stderr and exit code 2 for the
/// last), before a window or the migration can start.
pub(crate) fn parse() -> Action {
    match parse_from(std::env::args_os()) {
        Ok(action) => action,
        Err(error) => {
            // A Windows release build has no console of its own: join the one
            // it was started from so the text is seen.
            console::attach();
            let code = error.exit_code();
            // A closed pipe is not worth a panic: nothing else to do about it.
            let _ = error.print();
            std::process::exit(code);
        }
    }
}

pub(crate) fn parse_from<I>(args: I) -> Result<Action, clap::Error>
where
    I: IntoIterator<Item = OsString>,
{
    let args = args.into_iter().filter(|arg| !is_serial_number(arg));
    let cli = Cli::try_parse_from(args)?;
    Ok(if cli.mcp {
        Action::Mcp
    } else if let Some(command) = cli.command {
        Action::Run(RunKind::Command(command))
    } else if let Some(path) = cli.folder {
        Action::Run(RunKind::Folder(open::Folder {
            path,
            name: cli.name,
            orchestrator: !cli.no_orchestrator,
        }))
    } else {
        Action::OpenApp
    })
}

/// `-psn_0_12345`, see the module's inventory.
fn is_serial_number(arg: &OsString) -> bool {
    arg.to_str().is_some_and(|arg| arg.starts_with("-psn_"))
}

/// `teskad <folder>`: the folder checked and, when an app is running, handed
/// to it. `Ok(Some(request))` means no app is running and this process is to
/// become it, starting on `request`; `Ok(None)` is done (exit code 0).
/// The messages go to the terminal, here.
pub(crate) fn open_folder(
    folder: open::Folder,
) -> Result<Option<crate::workspace_dialog::open_folder::OpenRequest>, ExitCode> {
    console::attach();
    match open::resolve(folder) {
        Ok(open::Outcome::Handed(said)) => {
            println!("{said}");
            Ok(None)
        }
        Ok(open::Outcome::Start(request)) => Ok(Some(request)),
        Err(error) => {
            eprintln!("teskad: {error}");
            Err(ExitCode::FAILURE)
        }
    }
}

/// The command of a [`RunKind`], run to its end.
pub(crate) fn run(kind: RunKind) -> ExitCode {
    console::attach();
    match kind {
        // Started by `main`, which may have to become the app.
        RunKind::Folder(_) => unreachable!("main opens a folder with `open_folder`"),
        RunKind::Command(Command::Workspaces(args)) => remote::workspaces(args),
        RunKind::Command(Command::Panes(args)) => remote::panes(args),
        RunKind::Command(Command::Send(args)) => remote::send(args),
        RunKind::Command(Command::Board(args)) => remote::board(args),
        RunKind::Command(Command::Worktrees(args)) => worktrees::run(args),
        RunKind::Command(Command::Doctor(args)) => doctor::run(args),
        RunKind::Command(Command::Completions(args)) => completions::run(args),
    }
}

/// The message of a command that is declared and not written yet, on stderr,
/// with exit code 1.
// No command is left declared-only since `<folder>` was written; kept for the next
// one that is declared before it is built.
#[allow(dead_code)]
pub(crate) fn not_implemented(what: &str) -> ExitCode {
    eprintln!("teskad {what}: not implemented yet");
    ExitCode::FAILURE
}

/// The command's declaration, for the completions and the man page.
// Read by `completions` and the man page of CLI 4/4; only the tests use it yet.
#[allow(dead_code)]
pub(crate) fn command() -> clap::Command {
    Cli::command()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Action, clap::Error> {
        parse_from(
            std::iter::once("teskad")
                .chain(args.iter().copied())
                .map(OsString::from),
        )
    }

    fn kind(args: &[&str]) -> clap::error::ErrorKind {
        parse(args).unwrap_err().kind()
    }

    #[test]
    fn no_argument_opens_the_app() {
        assert_eq!(parse(&[]).unwrap(), Action::OpenApp);
    }

    #[test]
    fn mcp_is_the_mcp_server() {
        assert_eq!(parse(&["--mcp"]).unwrap(), Action::Mcp);
    }

    #[test]
    fn mode_after_double_dash_opens_the_app_as_before() {
        assert_eq!(parse(&["--", "mode", "a", "b"]).unwrap(), Action::OpenApp);
        assert_eq!(parse(&["--"]).unwrap(), Action::OpenApp);
    }

    #[test]
    fn macos_serial_number_is_ignored() {
        assert_eq!(parse(&["-psn_0_12345"]).unwrap(), Action::OpenApp);
    }

    #[test]
    fn help_and_version_end_before_the_app() {
        use clap::error::ErrorKind::{DisplayHelp, DisplayVersion};
        assert_eq!(kind(&["--help"]), DisplayHelp);
        assert_eq!(kind(&["-h"]), DisplayHelp);
        assert_eq!(kind(&["--version"]), DisplayVersion);
        assert_eq!(kind(&["-V"]), DisplayVersion);
    }

    #[test]
    fn version_line_is_name_then_cargo_version() {
        let error = parse(&["--version"]).unwrap_err();
        assert_eq!(
            error.to_string().trim(),
            format!("teskad {}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn help_lists_the_options_and_commands() {
        let help = parse(&["--help"]).unwrap_err().to_string();
        for word in [
            "--mcp",
            "--help",
            "--version",
            "workspaces",
            "panes",
            "send",
            "board",
            "worktrees",
            "doctor",
            "completions",
            "[FOLDER]",
        ] {
            assert!(help.contains(word), "{word} missing from:\n{help}");
        }
    }

    #[test]
    fn unknown_argument_is_an_error_that_points_to_help() {
        let error = parse(&["--nope"]).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        assert_eq!(error.exit_code(), 2);
        let text = error.to_string();
        assert!(text.contains("--nope"), "{text}");
        assert!(text.contains("--help"), "{text}");
    }

    #[test]
    fn declared_commands_parse() {
        let command = |args: &[&str]| match parse(args).unwrap() {
            Action::Run(RunKind::Command(command)) => command,
            other => panic!("{other:?}"),
        };
        assert!(matches!(command(&["workspaces"]), Command::Workspaces(_)));
        assert!(matches!(command(&["panes"]), Command::Panes(_)));
        assert!(matches!(command(&["board", "--json"]), Command::Board(_)));
        assert!(matches!(
            command(&["workspaces", "--json"]),
            Command::Workspaces(_)
        ));
        assert!(matches!(command(&["send", "1", "hello"]), Command::Send(_)));
        assert!(matches!(command(&["worktrees"]), Command::Worktrees(_)));
        assert!(matches!(
            command(&["worktrees", "--json"]),
            Command::Worktrees(_)
        ));
        assert!(matches!(
            command(&["worktrees", "clean", "--yes"]),
            Command::Worktrees(_)
        ));
        assert!(matches!(
            command(&[
                "worktrees",
                "clean",
                "--include-unmerged",
                "--workspace",
                "x"
            ]),
            Command::Worktrees(_)
        ));
        assert!(matches!(command(&["doctor"]), Command::Doctor(_)));
        assert!(matches!(
            command(&["completions", "bash"]),
            Command::Completions(_)
        ));
        assert_eq!(
            kind(&["completions", "nushellish"]),
            clap::error::ErrorKind::InvalidValue
        );
    }

    #[test]
    fn a_folder_is_a_command_of_its_own() {
        assert!(matches!(
            parse(&["some/dir"]).unwrap(),
            Action::Run(RunKind::Folder(_))
        ));
    }

    fn folder(args: &[&str]) -> open::Folder {
        match parse(args).unwrap() {
            Action::Run(RunKind::Folder(folder)) => folder,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_folder_takes_the_options_of_teskad_node_workspace_add() {
        let plain = folder(&["."]);
        assert_eq!(plain.path, std::path::PathBuf::from("."));
        assert_eq!(plain.name, None);
        assert!(plain.orchestrator);

        let named = folder(&["with space/dir", "--name", "Shop", "--no-orchestrator"]);
        assert_eq!(named.path, std::path::PathBuf::from("with space/dir"));
        assert_eq!(named.name.as_deref(), Some("Shop"));
        assert!(!named.orchestrator);
        // The options may come first, too.
        assert_eq!(folder(&["--name", "X", "dir"]).name.as_deref(), Some("X"));
    }

    #[test]
    fn the_folder_options_mean_nothing_without_a_folder() {
        assert_eq!(
            kind(&["--name", "X"]),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert_eq!(
            kind(&["--no-orchestrator"]),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn help_says_how_to_open_a_folder() {
        let help = parse(&["--help"]).unwrap_err().to_string();
        for word in [
            "Usage: teskad [OPTIONS] [FOLDER]",
            "--name",
            "--no-orchestrator",
        ] {
            assert!(help.contains(word), "{word} missing from:\n{help}");
        }
    }

    #[test]
    fn declared_commands_are_not_implemented_yet() {
        // Not a process exit: the exit code is what `main` returns.
        assert_eq!(
            format!("{:?}", not_implemented("doctor")),
            format!("{:?}", ExitCode::FAILURE)
        );
    }

    #[test]
    fn the_declaration_is_consistent() {
        command().debug_assert();
    }
}
