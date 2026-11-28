//! `pdrive`: daemon and command-line client.
//!
//! This crate wires the pure engine to the real world: local filesystem, state database,
//! system keyring, IPC between the daemon and the CLI. The binary in `main.rs` stays a
//! thin shell around [`run`] so that everything is reachable from tests.
//!
//! See `ARCHITECTURE.md` at the repository root.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use pdrive_proton::account::{
    FetchUserInfoError, KeyUnlockFailure, UnlockAccountKeysError, UnlockKeyChainError,
    fetch_user_info, unlock_account_keys,
};
use pdrive_proton::api::{ApiBase, ApiClient, NetworkPolicy};
use pdrive_proton::session::{AuthenticatedClient, FileSessionStore, RequestError};

/// What the process should report to its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Success,
    /// The command ran and failed (exit code 1).
    Failure,
    /// The command line itself is wrong (exit code 2).
    Usage,
}

/// The environment variables `pdrive` reads, gathered by `main` so that [`run`] stays a
/// function of its inputs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environment {
    /// `PDRIVE_SESSION_FILE`: imported session, when `--session-file` is not given.
    pub session_file: Option<OsString>,
    /// `PDRIVE_API_URL`: API base override, accepted only on `127.0.0.1` (tests).
    pub api_url: Option<OsString>,
}

const THIRD_PARTY_NOTICE: &str =
    "This is a third-party application not officially supported by Proton.";

const SIGNED_OUT: &str =
    "Signed out: the Proton session has expired or was revoked. Sign in again.";

#[derive(Debug, Parser)]
#[command(
    name = "pdrive",
    version,
    about = "pdrive: unofficial Proton Drive sync client for Linux.",
    long_about = None,
    after_help = THIRD_PARTY_NOTICE,
    color = clap::ColorChoice::Never,
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show the Proton account in use, its storage, and whether its keys unlock.
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Whoami {
        /// Session file in rclone's format (also: `PDRIVE_SESSION_FILE`). Rewritten in place
        /// whenever the session is refreshed.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
    },
}

#[derive(Debug)]
pub enum RunError {
    /// The terminal or pipe we were asked to write to is gone.
    Output(std::io::Error),
}

/// Runs one invocation of the command line.
///
/// Output streams are parameters so tests can observe exactly what a user would see.
pub fn run(
    args: &[OsString],
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let cli = match Cli::try_parse_from(
        std::iter::once(OsString::from("pdrive")).chain(args.iter().cloned()),
    ) {
        Ok(cli) => cli,
        Err(error) => {
            let rendered = error.render().to_string();
            return if error.use_stderr() {
                write!(stderr, "{rendered}").map_err(RunError::Output)?;
                Ok(Exit::Usage)
            } else {
                write!(stdout, "{rendered}").map_err(RunError::Output)?;
                Ok(Exit::Success)
            };
        }
    };
    match cli.command {
        Command::Whoami { session_file } => whoami(session_file, environment, stdout, stderr),
    }
}

fn whoami(
    session_file: Option<PathBuf>,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let fail = |stderr: &mut dyn Write, message: &str| -> Result<Exit, RunError> {
        writeln!(stderr, "{message}").map_err(RunError::Output)?;
        Ok(Exit::Failure)
    };
    let Some(path) = session_file.or_else(|| environment.session_file.clone().map(PathBuf::from))
    else {
        return fail(
            stderr,
            "Not signed in: pass --session-file <PATH> or set PDRIVE_SESSION_FILE.",
        );
    };
    let base = match &environment.api_url {
        None => ApiBase::production(),
        Some(url) => match url.to_str().map(ApiBase::loopback) {
            Some(Ok(base)) => base,
            Some(Err(error)) => return fail(stderr, &format!("Error: {error}")),
            None => {
                return fail(
                    stderr,
                    "Error: the API base override must be http://127.0.0.1:<port>/",
                );
            }
        },
    };
    let store = match FileSessionStore::open(path) {
        Ok(store) => store,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let client = match AuthenticatedClient::new(
        ApiClient::new(base, NetworkPolicy::PRODUCTION),
        Box::new(store),
    ) {
        Ok(client) => client,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let user = match fetch_user_info(&client) {
        Ok(user) => user,
        Err(FetchUserInfoError::Request(RequestError::SessionExpired)) => {
            return fail(stderr, SIGNED_OUT);
        }
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    writeln!(stdout, "Logged in as {}", user.name.as_str()).map_err(RunError::Output)?;
    writeln!(
        stdout,
        "Used {} of {}",
        format_bytes(user.used_space.get()),
        format_bytes(user.max_space.get())
    )
    .map_err(RunError::Output)?;
    let keys = match unlock_account_keys(&client, &user.keys) {
        Ok(keys) => keys,
        Err(UnlockAccountKeysError::Request(RequestError::SessionExpired)) => {
            return fail(stderr, SIGNED_OUT);
        }
        Err(UnlockAccountKeysError::KeyChain(UnlockKeyChainError::WrongKeyPassphrase)) => {
            return fail(
                stderr,
                "Error: the key passphrase of this session does not unlock the account keys. \
                 Sign in again.",
            );
        }
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    writeln!(
        stdout,
        "Keys unlocked: {}, {}",
        plural(keys.user_keys().len(), "user key"),
        plural(keys.address_key_count(), "address key")
    )
    .map_err(RunError::Output)?;
    match keys.primary_address() {
        Some(address) if address.primary_key().is_some() => {
            writeln!(stdout, "Signing address: {}", address.email().as_str())
        }
        Some(address) => writeln!(
            stdout,
            "Signing address: none (the primary key of {} could not be unlocked)",
            address.email().as_str()
        ),
        None => writeln!(stdout, "Signing address: none (no enabled address)"),
    }
    .map_err(RunError::Output)?;
    if !keys.failures().is_empty() {
        writeln!(
            stderr,
            "Warning: {} could not be unlocked; what they protect is unreadable:",
            plural(keys.failures().len(), "key")
        )
        .map_err(RunError::Output)?;
        for failure in keys.failures() {
            match failure {
                KeyUnlockFailure::UserKey { key_id, error } => {
                    writeln!(stderr, "  user key {}: {error}", key_id.as_str())
                }
                KeyUnlockFailure::AddressKey {
                    address_id,
                    key_id,
                    error,
                } => {
                    let email = keys
                        .addresses()
                        .iter()
                        .find(|address| address.id() == address_id)
                        .map_or(address_id.as_str(), |address| address.email().as_str());
                    writeln!(
                        stderr,
                        "  address key {} of {email}: {error}",
                        key_id.as_str()
                    )
                }
            }
            .map_err(RunError::Output)?;
        }
    }
    Ok(Exit::Success)
}

/// `1 user key`, `2 user keys`.
fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// Binary units, one decimal, like `1.5 GiB`; whole numbers without the decimal.
fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let value = u128::from(bytes);
    let mut unit_size: u128 = 1024;
    let mut chosen = ("KiB", 0);
    for unit in UNITS {
        // Tenths, rounded half up, in integers: no float conversion of a byte count. The unit
        // is chosen after rounding, so that 1048575 bytes read "1 MiB", not "1024 KiB".
        let tenths = (value * 10 + unit_size / 2) / unit_size;
        chosen = (unit, tenths);
        if tenths < 10 * 1024 {
            break;
        }
        unit_size *= 1024;
    }
    let (chosen, tenths) = chosen;
    let (whole, fraction) = (tenths / 10, tenths % 10);
    if fraction == 0 {
        format!("{whole} {chosen}")
    } else {
        format!("{whole}.{fraction} {chosen}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invoke(args: &[&str]) -> (Exit, String, String) {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let exit = run(&args, &Environment::default(), &mut stdout, &mut stderr).unwrap();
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
        assert!(stdout.contains(THIRD_PARTY_NOTICE));
        assert!(stdout.contains("whoami"));
    }

    #[test]
    fn whoami_help_states_the_client_is_unofficial() {
        let (exit, stdout, _) = invoke(&["whoami", "--help"]);

        assert_eq!(exit, Exit::Success);
        assert!(stdout.contains(THIRD_PARTY_NOTICE));
        assert!(stdout.contains("--session-file"));
    }

    #[test]
    fn whoami_without_session_fails_clearly() {
        let (exit, stdout, stderr) = invoke(&["whoami"]);

        assert_eq!(exit, Exit::Failure);
        assert!(stdout.is_empty());
        assert!(stderr.contains("PDRIVE_SESSION_FILE"));
    }

    #[test]
    fn counts_agree_with_their_noun() {
        assert_eq!(plural(0, "user key"), "0 user keys");
        assert_eq!(plural(1, "user key"), "1 user key");
        assert_eq!(plural(2, "address key"), "2 address keys");
    }

    #[test]
    fn bytes_are_formatted_in_binary_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1 KiB");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(1_288_490_189), "1.2 GiB");
        assert_eq!(format_bytes(536_870_912_000), "500 GiB");
        assert_eq!(format_bytes(1024 * 1024 - 1), "1 MiB");
        assert_eq!(format_bytes(u64::MAX), "16 EiB");
    }
}
