//! `pdrive`: daemon and command-line client.
//!
//! This crate wires the pure engine to the real world: local filesystem, state database,
//! system keyring, IPC between the daemon and the CLI. The binary in `main.rs` stays a
//! thin shell around [`run`] so that everything is reachable from tests.
//!
//! See `ARCHITECTURE.md` at the repository root.

use std::io::Write;

/// What the process should report to its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Success,
    Usage,
}

const USAGE: &str = "\
pdrive: unofficial Proton Drive sync client for Linux (not supported by Proton)

Usage:
  pdrive --version    Print the version
  pdrive --help       Print this help
";

#[derive(Debug)]
pub enum RunError {
    /// The terminal or pipe we were asked to write to is gone.
    Output(std::io::Error),
}

/// Runs one invocation of the command line.
///
/// Output streams are parameters so tests can observe exactly what a user would see.
pub fn run(
    args: &[String],
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let arguments: Vec<&str> = args.iter().map(String::as_str).collect();
    match arguments.as_slice() {
        ["--version"] => {
            writeln!(stdout, "pdrive {}", env!("CARGO_PKG_VERSION")).map_err(RunError::Output)?;
            Ok(Exit::Success)
        }
        ["--help"] => {
            write!(stdout, "{USAGE}").map_err(RunError::Output)?;
            Ok(Exit::Success)
        }
        _ => {
            write!(stderr, "{USAGE}").map_err(RunError::Output)?;
            Ok(Exit::Usage)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invoke(args: &[&str]) -> (Exit, String, String) {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let exit = run(&args, &mut stdout, &mut stderr).unwrap();
        (
            exit,
            String::from_utf8(stdout).unwrap(),
            String::from_utf8(stderr).unwrap(),
        )
    }

    #[test]
    fn version_goes_to_stdout() {
        let (exit, stdout, stderr) = invoke(&["--version"]);

        assert_eq!(exit, Exit::Success);
        assert_eq!(stdout, format!("pdrive {}\n", env!("CARGO_PKG_VERSION")));
        assert!(stderr.is_empty());
    }

    #[test]
    fn unknown_command_prints_usage_on_stderr() {
        let (exit, stdout, stderr) = invoke(&["frobnicate"]);

        assert_eq!(exit, Exit::Usage);
        assert!(stdout.is_empty());
        assert!(stderr.contains("Usage:"));
    }

    #[test]
    fn help_states_the_client_is_unofficial() {
        let (exit, stdout, _) = invoke(&["--help"]);

        assert_eq!(exit, Exit::Success);
        assert!(stdout.contains("not supported by Proton"));
    }
}
