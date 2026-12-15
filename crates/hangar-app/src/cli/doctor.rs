//! `teskad doctor`: check the installation. CLI 4/4 fills this in.

use std::process::ExitCode;

use clap::Args as ClapArgs;

#[derive(ClapArgs, Debug)]
pub(crate) struct Args {}

pub(super) fn run(_args: Args) -> ExitCode {
    super::not_implemented("doctor")
}
