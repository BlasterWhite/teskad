//! `teskad <folder>`: open a folder as a workspace. CLI 2/4 fills this in.

use std::path::PathBuf;
use std::process::ExitCode;

/// The positional argument. A path is not checked here: CLI 2/4 decides what
/// a missing folder or a file means.
pub(crate) type Folder = PathBuf;

pub(super) fn run(_folder: Folder) -> ExitCode {
    super::not_implemented("<folder>")
}
