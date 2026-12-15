//! `teskad completions <bash|zsh|fish>` writes the completion script on
//! stdout, and `teskad completions --man` the man page (roff). Both are built
//! from the declaration in `cli.rs` (`clap_complete`, `clap_mangen`), so they
//! cannot drift from the options. The Linux packages install them
//! (`packaging/linux/build.sh`, `nix/package.nix`); on Windows there is
//! nothing to install, and the command still works.

use std::io::Write;
use std::process::ExitCode;

use clap::{Args as ClapArgs, ValueEnum};
use clap_complete::Shell;

/// The shells with a script. Narrower than `clap_complete::Shell` on purpose:
/// those three are the ones the packages ship and the tests cover.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flavour {
    Bash,
    Zsh,
    Fish,
}

#[derive(ClapArgs, Debug)]
pub(crate) struct Args {
    /// The shell to write the script for
    #[arg(required_unless_present = "man")]
    shell: Option<Flavour>,
    /// Write the man page (teskad.1) instead, for the packages
    #[arg(long, conflicts_with = "shell")]
    man: bool,
}

pub(super) fn run(args: Args) -> ExitCode {
    let bytes = match (args.shell, args.man) {
        (Some(shell), _) => script(shell),
        (None, _) => match man_page() {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!("teskad completions: {error}");
                return ExitCode::FAILURE;
            }
        },
    };
    // Built whole first, then written: a closed pipe (`| head`) is not an error.
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(&bytes).and_then(|()| out.flush());
    ExitCode::SUCCESS
}

pub(super) fn script(flavour: Flavour) -> Vec<u8> {
    let shell = match flavour {
        Flavour::Bash => Shell::Bash,
        Flavour::Zsh => Shell::Zsh,
        Flavour::Fish => Shell::Fish,
    };
    let mut bytes = Vec::new();
    clap_complete::generate(shell, &mut super::command(), "teskad", &mut bytes);
    bytes
}

pub(super) fn man_page() -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    clap_mangen::Man::new(super::command()).render(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(bytes: Vec<u8>) -> String {
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn each_script_names_the_command_and_its_subcommands() {
        for flavour in [Flavour::Bash, Flavour::Zsh, Flavour::Fish] {
            let script = text(script(flavour));
            for word in ["teskad", "doctor", "completions", "mcp"] {
                assert!(script.contains(word), "{flavour:?}: {word} missing");
            }
        }
    }

    #[test]
    fn scripts_use_each_shell_s_own_entry_point() {
        assert!(text(script(Flavour::Bash)).contains("complete -F _teskad"));
        assert!(text(script(Flavour::Zsh)).starts_with("#compdef teskad"));
        assert!(text(script(Flavour::Fish)).contains("complete -c teskad"));
    }

    #[test]
    fn the_man_page_is_roff_with_the_options_and_commands() {
        let page = text(man_page().unwrap());
        assert!(
            page.contains(".TH teskad 1"),
            "{}",
            &page[..80.min(page.len())]
        );
        for word in ["\\-\\-mcp", "doctor", "completions", "SYNOPSIS"] {
            assert!(page.contains(word), "{word} missing");
        }
    }

    #[test]
    fn bash_script_is_valid_bash() {
        // `bash -n` parses without running. Skipped where bash is not there.
        let Ok(mut child) = std::process::Command::new("bash")
            .arg("-n")
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        else {
            return;
        };
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&script(Flavour::Bash))
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
