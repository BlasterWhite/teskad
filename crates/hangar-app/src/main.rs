//! Hangar's window, natively.
//!
//! See docs/native/PLAN.md, "hangar-app", and crates/hangar-app/PACKAGES.md
//! for how this crate is split between packages.

// Prevents an extra console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cli;
mod commands;
mod ctx;
mod message;
mod services;
mod shell;
mod state;

// One directory per package (PACKAGES.md), each owned by its package.
mod accounts;
mod board;
mod chat_view;
mod consent_card;
mod control;
mod discord;
mod git_flow;
mod git_ui;
mod inspector;
mod keymap;
mod kit_tabs;
mod kits;
mod mcp;
mod memory;
mod mobile;
mod model3d_view;
mod navigator;
mod needs_you;
mod nodes;
mod orchestration;
mod orchestration_ui;
mod palette;
mod pane_menu;
mod panes;
mod panes_logic;
mod preview;
mod saved_commands;
mod session_picker;
mod settings;
mod stats;
mod status_bar;
mod toolbar;
mod update_banner;
mod voice;
mod workspace_dialog;

fn main() -> std::process::ExitCode {
    // The arguments are read once, before anything touches a folder or opens
    // a window: `--help`, `--version` and a usage error end the process inside
    // `cli::parse` (src/cli.rs).
    match cli::parse() {
        // Same executable, two roles: `--mcp` turns it into a stdio MCP server
        // for agent CLIs. Shipping one binary means agent configs only ever need
        // this path. Nothing runs before it (no dev guard, no migration) and
        // nothing may reach stdout, which carries the protocol.
        cli::Action::Mcp => {
            services::core::run_mcp();
            std::process::ExitCode::SUCCESS
        }
        // `teskad <folder>`: an app that is running is handed the folder and
        // this process ends; otherwise it becomes the app, on that folder.
        cli::Action::Run(cli::RunKind::Folder(folder)) => match cli::open_folder(folder) {
            Ok(None) => std::process::ExitCode::SUCCESS,
            Ok(Some(request)) => start(Some(request)),
            Err(code) => code,
        },
        cli::Action::Run(kind) => cli::run(kind),
        cli::Action::OpenApp => start(None),
    }
}

fn start(open: Option<workspace_dialog::open_folder::OpenRequest>) -> std::process::ExitCode {
    match open_app(open) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn open_app(open: Option<workspace_dialog::open_folder::OpenRequest>) -> iced::Result {
    if let Err(refusal) = dev_guard() {
        eprintln!("{refusal}");
        std::process::exit(2);
    }
    // Before anything reads or writes a folder: the official app's data is
    // copied into Teskad's own the first time (hangar_core::migrate).
    report_migration(&hangar_core::migrate::run_at_startup());
    app::run(open)
}

/// What the first-launch import did, on stderr: it never stops the start, a
/// failed copy leaves Teskad empty and is tried again at the next launch.
fn report_migration(report: &hangar_core::migrate::Report) {
    use hangar_core::migrate::Outcome;
    for (to, outcome) in &report.pairs {
        match outcome {
            Outcome::Imported { files } => {
                eprintln!(
                    "Imported {files} files of the official app into {}",
                    to.display()
                );
            }
            Outcome::Failed(why) => eprintln!("Could not import the official app's data: {why}"),
            Outcome::Skipped(_) => {}
        }
    }
    for project in &report.rewritten_projects {
        eprintln!("Pointed {}/.mcp.json at this app", project.display());
    }
    for project in &report.renamed_projects {
        eprintln!(
            "Renamed the hangar server of {}/.mcp.json to teskad",
            project.display()
        );
    }
}

/// A development build refuses to start on the installed {APP_NAME}'s data.
///
/// The native app is written on machines where the released Hangar runs, and
/// both use the same folders: `state.json`, the endpoint file agents find the
/// app by, the Claude Code mods. A debug build started plainly would answer
/// agents in the real app's place and could rewrite the person's workspaces.
/// `scripts/native-dev.sh` sets both variables to a folder of its own;
/// `TESKAD_DEV_USE_REAL_DATA=1` is the deliberate way past this. A release
/// build is the real app and never checks.
fn dev_guard() -> Result<(), String> {
    if !cfg!(debug_assertions) {
        return Ok(());
    }
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if set("TESKAD_DEV_USE_REAL_DATA") || (set("TESKAD_DATA_ROOT") && set("TESKAD_ENDPOINT_FILE")) {
        return Ok(());
    }
    let app = hangar_i18n::APP_NAME;
    Err(format!(
        "This development build would use the installed {app}'s data \
         (state.json, the agents' endpoint file).\n\
         Run it with scripts/native-dev.sh, which keeps it under target/dev-home/, \
         or set TESKAD_DATA_ROOT and TESKAD_ENDPOINT_FILE yourself \
         (TESKAD_DEV_USE_REAL_DATA=1 to use the real data on purpose)."
    ))
}
