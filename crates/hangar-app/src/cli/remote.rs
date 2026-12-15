//! Commands that drive the running app from a shell: `workspaces`, `panes`,
//! `send`, `board`. CLI 3/4 fills this in; each command's flags go in its own
//! `Args` struct, so `cli.rs` does not change.

use std::process::ExitCode;

use clap::Args;

#[derive(Args, Debug)]
pub(crate) struct WorkspacesArgs {
    /// Print JSON instead of a table
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub(crate) struct PanesArgs {
    /// Print JSON instead of a table
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub(crate) struct SendArgs {
    /// The pane to type into
    pane: String,
    /// What to type
    #[arg(required = true, num_args = 1..)]
    text: Vec<String>,
}

#[derive(Args, Debug)]
pub(crate) struct BoardArgs {
    /// Print JSON instead of a table
    #[arg(long)]
    json: bool,
}

pub(super) fn workspaces(_args: WorkspacesArgs) -> ExitCode {
    super::not_implemented("workspaces")
}

pub(super) fn panes(_args: PanesArgs) -> ExitCode {
    super::not_implemented("panes")
}

pub(super) fn send(_args: SendArgs) -> ExitCode {
    super::not_implemented("send")
}

pub(super) fn board(_args: BoardArgs) -> ExitCode {
    super::not_implemented("board")
}
