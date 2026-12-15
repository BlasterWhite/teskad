//! `teskad completions <shell>`: the completion script. CLI 4/4 fills this in
//! with `clap_complete::generate(shell, &mut super::command(), "teskad", …)`.

use std::process::ExitCode;

use clap::Args as ClapArgs;
use clap_complete::Shell;

#[derive(ClapArgs, Debug)]
pub(crate) struct Args {
    /// The shell to write the script for
    shell: Shell,
}

pub(super) fn run(_args: Args) -> ExitCode {
    super::not_implemented("completions")
}
