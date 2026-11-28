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
    AccountKeys, FetchUserInfoError, KeyUnlockFailure, UnlockAccountKeysError, UnlockKeyChainError,
    fetch_user_info, unlock_account_keys,
};
use pdrive_proton::api::{ApiBase, ApiClient, NetworkPolicy};
use pdrive_proton::crypto::VerificationResult;
use pdrive_proton::drive::{
    DisplayPath, ListFolderError, ListedNode, NodeKind, NodeState, OpenMyFilesError, RemoteNode,
    ResolvePathError, SignedPart, list_folder, open_my_files, resolve_path,
};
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
    /// List a folder of "My files" (decrypted names; no file content is downloaded).
    #[command(after_help = THIRD_PARTY_NOTICE)]
    Ls {
        /// Also show type, real size, modification time, SHA-1, revision and signature state,
        /// and the entries that are not in the folder for the user (drafts, trash).
        #[arg(short, long)]
        long: bool,
        /// Session file in rclone's format (also: `PDRIVE_SESSION_FILE`). Rewritten in place
        /// whenever the session is refreshed.
        #[arg(long, value_name = "PATH")]
        session_file: Option<PathBuf>,
        /// Folder (or file) in "My files", from its root: `/`, `/Documents/2026`.
        #[arg(default_value = "/")]
        path: String,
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
        Command::Ls {
            long,
            session_file,
            path,
        } => ls(long, session_file, &path, environment, stdout, stderr),
    }
}

fn fail(stderr: &mut dyn Write, message: &str) -> Result<Exit, RunError> {
    writeln!(stderr, "{message}").map_err(RunError::Output)?;
    Ok(Exit::Failure)
}

/// Opens the imported session against the API. `Err` is the message for the user.
fn connect(
    session_file: Option<PathBuf>,
    environment: &Environment,
) -> Result<AuthenticatedClient, String> {
    let Some(path) = session_file.or_else(|| environment.session_file.clone().map(PathBuf::from))
    else {
        return Err(
            "Not signed in: pass --session-file <PATH> or set PDRIVE_SESSION_FILE.".to_owned(),
        );
    };
    let base = match &environment.api_url {
        None => ApiBase::production(),
        Some(url) => match url.to_str().map(ApiBase::loopback) {
            Some(Ok(base)) => base,
            Some(Err(error)) => return Err(format!("Error: {error}")),
            None => {
                return Err(
                    "Error: the API base override must be http://127.0.0.1:<port>/".to_owned(),
                );
            }
        },
    };
    let store = FileSessionStore::open(path).map_err(|error| format!("Error: {error}"))?;
    AuthenticatedClient::new(
        ApiClient::new(base, NetworkPolicy::PRODUCTION),
        Box::new(store),
    )
    .map_err(|error| format!("Error: {error}"))
}

/// The account's keys, or the message for the user.
fn account_keys(client: &AuthenticatedClient) -> Result<AccountKeys, String> {
    let user = match fetch_user_info(client) {
        Ok(user) => user,
        Err(FetchUserInfoError::Request(RequestError::SessionExpired)) => {
            return Err(SIGNED_OUT.to_owned());
        }
        Err(error) => return Err(format!("Error: {error}")),
    };
    unlock_account_keys(client, &user.keys).map_err(unlock_error_message)
}

fn unlock_error_message(error: UnlockAccountKeysError) -> String {
    match error {
        UnlockAccountKeysError::Request(RequestError::SessionExpired) => SIGNED_OUT.to_owned(),
        UnlockAccountKeysError::KeyChain(UnlockKeyChainError::WrongKeyPassphrase) => {
            "Error: the key passphrase of this session does not unlock the account keys. \
             Sign in again."
                .to_owned()
        }
        error => format!("Error: {error}"),
    }
}

fn ls(
    long: bool,
    session_file: Option<PathBuf>,
    path: &str,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let path = match DisplayPath::parse(path) {
        Ok(path) => path,
        Err(error) => {
            writeln!(stderr, "Error: {error}").map_err(RunError::Output)?;
            return Ok(Exit::Usage);
        }
    };
    let client = match connect(session_file, environment) {
        Ok(client) => client,
        Err(message) => return fail(stderr, &message),
    };
    let account = match account_keys(&client) {
        Ok(account) => account,
        Err(message) => return fail(stderr, &message),
    };
    let my_files = match open_my_files(&client, &account) {
        Ok(my_files) => my_files,
        Err(OpenMyFilesError::Request(RequestError::SessionExpired)) => {
            return fail(stderr, SIGNED_OUT);
        }
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let resolved = match resolve_path(&client, &account, &my_files, &path) {
        Ok(resolved) => resolved,
        Err(ResolvePathError::List(ListFolderError::Request(RequestError::SessionExpired))) => {
            return fail(stderr, SIGNED_OUT);
        }
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let entries: Vec<RemoteNode> = match resolved.folder() {
        Some(folder) => match list_folder(&client, &account, &my_files, folder) {
            Ok(children) => children.into_iter().map(ListedNode::into_node).collect(),
            Err(ListFolderError::Request(RequestError::SessionExpired)) => {
                return fail(stderr, SIGNED_OUT);
            }
            Err(error) => return fail(stderr, &format!("Error: {error}")),
        },
        None if resolved.node().kind == NodeKind::Folder => {
            return fail(
                stderr,
                &format!("Error: {path}: its key cannot be unlocked, its content is unreadable"),
            );
        }
        // `ls` of a file shows that file, like ls(1).
        None => vec![resolved.node().clone()],
    };
    let rendered = render_listing(entries, long);
    for line in &rendered.lines {
        writeln!(stdout, "{line}").map_err(RunError::Output)?;
    }
    for warning in &rendered.warnings {
        writeln!(stderr, "Warning: {warning}").map_err(RunError::Output)?;
    }
    Ok(Exit::Success)
}

/// What `pdrive ls` prints: one line per entry, and the problems to report.
#[derive(Debug, Default, PartialEq, Eq)]
struct Listing {
    lines: Vec<String>,
    warnings: Vec<String>,
}

const UNREADABLE_NAME: &str = "<name cannot be decrypted>";

/// Sorted by name (byte order, like `LC_ALL=C ls`), unreadable names last. Folders end with
/// `/`. Trashed nodes and drafts are not in the folder for the user: shown only with `--long`.
fn render_listing(mut entries: Vec<RemoteNode>, long: bool) -> Listing {
    entries.sort_by(|left, right| match (&left.name, &right.name) {
        (Ok(left), Ok(right)) => left.cmp(right),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => left.link_id.cmp(&right.link_id),
    });
    let mut listing = Listing::default();
    let mut rows: Vec<[String; 7]> = Vec::new();
    for node in &entries {
        if !long && node.state != NodeState::Active {
            continue;
        }
        let mut name = match &node.name {
            Ok(name) => name.as_str().to_owned(),
            Err(_) => UNREADABLE_NAME.to_owned(),
        };
        if node.kind == NodeKind::Folder {
            name.push('/');
        }
        match node.state {
            NodeState::Active => {}
            NodeState::Trashed => name.push_str("  (trashed)"),
            NodeState::Draft => name.push_str("  (draft: upload not finished)"),
        }
        let shown = || match &node.name {
            Ok(name) => format!("{name:?}"),
            Err(_) => format!("entry {}", node.link_id),
        };
        if let Err(error) = &node.name {
            listing
                .warnings
                .push(format!("entry {}: {error}", node.link_id));
        }
        if let Err(error) = &node.node_key {
            listing.warnings.push(format!("{}: {error}", shown()));
        }
        if let Err(error) = &node.attributes {
            listing.warnings.push(format!(
                "{}: its attributes are unreadable: {error}",
                shown()
            ));
        }
        if !long {
            listing.lines.push(name);
            continue;
        }
        let attributes = node.attributes.as_ref().ok();
        let size = match (node.kind, attributes.and_then(|attributes| attributes.size)) {
            (NodeKind::Folder, _) => "-".to_owned(),
            (NodeKind::File, Some(size)) => size.get().to_string(),
            (NodeKind::File, None) => "?".to_owned(),
        };
        let modified = attributes
            .and_then(|attributes| attributes.modification_time)
            .map_or_else(
                || "-".to_owned(),
                |time| {
                    let (year, month, day, hour, minute, _) = time.utc();
                    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
                },
            );
        let sha1 = attributes
            .and_then(|attributes| attributes.sha1)
            .map_or_else(|| "-".to_owned(), |sha1| sha1.to_string());
        let revision = node
            .revision
            .as_ref()
            .map_or_else(|| "-".to_owned(), |revision| revision.as_str().to_owned());
        let signature = match node.signatures.first_problem() {
            None => "valid".to_owned(),
            Some((part, result)) => {
                let part = match part {
                    SignedPart::NodeKey => "key",
                    SignedPart::Name => "name",
                    SignedPart::HashKey => "hash key",
                    SignedPart::Attributes => "attributes",
                };
                let result = match result {
                    VerificationResult::Valid => "valid",
                    VerificationResult::Invalid => "invalid",
                    VerificationResult::NotSigned => "not signed",
                    VerificationResult::NoKey => "unknown signer",
                };
                format!("{part} {result}")
            }
        };
        let kind = match node.kind {
            NodeKind::Folder => "folder",
            NodeKind::File => "file",
        };
        rows.push([
            kind.to_owned(),
            size,
            modified,
            sha1,
            revision,
            signature,
            name,
        ]);
    }
    if long {
        let header = [
            "TYPE",
            "SIZE",
            "MODIFIED (UTC)",
            "SHA-1",
            "REVISION",
            "SIGNATURE",
            "NAME",
        ]
        .map(str::to_owned);
        let mut widths = header.clone().map(|cell| cell.chars().count());
        for row in &rows {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(cell.chars().count());
            }
        }
        for row in std::iter::once(&header).chain(&rows) {
            let mut line = String::new();
            for (index, (cell, width)) in row.iter().zip(widths).enumerate() {
                let padding = width.saturating_sub(cell.chars().count());
                if index == 1 {
                    // Sizes align to the right, like ls -l.
                    line.push_str(&" ".repeat(padding));
                    line.push_str(cell);
                } else if index + 1 == row.len() {
                    line.push_str(cell);
                } else {
                    line.push_str(cell);
                    line.push_str(&" ".repeat(padding));
                }
                if index + 1 < row.len() {
                    line.push_str("  ");
                }
            }
            listing.lines.push(line);
        }
    }
    listing
}

fn whoami(
    session_file: Option<PathBuf>,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let client = match connect(session_file, environment) {
        Ok(client) => client,
        Err(message) => return fail(stderr, &message),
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
        Err(error) => return fail(stderr, &unlock_error_message(error)),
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
    use pdrive_proton::account::ByteCount;
    use pdrive_proton::drive::{
        Attributes, ModificationTime, NameError, NodeName, Sha1Digest, Signatures,
    };
    use pdrive_proton::ids::{LinkId, RevisionId};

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
    fn ls_refuses_a_relative_path_before_connecting() {
        let (exit, stdout, stderr) = invoke(&["ls", "Documents"]);

        assert_eq!(exit, Exit::Usage);
        assert!(stdout.is_empty());
        assert!(stderr.contains("starts with `/`"), "{stderr}");
    }

    fn node(name: Result<&str, NameError>, kind: NodeKind, id: &str) -> RemoteNode {
        RemoteNode {
            link_id: LinkId::new(id.to_owned()).unwrap(),
            parent: Some(LinkId::new("parent".to_owned()).unwrap()),
            kind,
            state: NodeState::Active,
            name: name.map(|name| NodeName::new(name.to_owned()).unwrap()),
            revision: None,
            attributes: Ok(Attributes::default()),
            node_key: Ok(()),
            signatures: Signatures {
                node_key: Some(VerificationResult::Valid),
                name: Some(VerificationResult::Valid),
                hash_key: None,
                attributes: None,
            },
        }
    }

    fn file(name: &str, id: &str) -> RemoteNode {
        RemoteNode {
            revision: Some(RevisionId::new(format!("rev-{id}")).unwrap()),
            attributes: Ok(Attributes {
                size: Some(ByteCount::new(1_234)),
                sha1: Sha1Digest::from_hex("a9993e364706816aba3e25717850c26c9cd0d89d"),
                modification_time: ModificationTime::parse_rfc3339("2026-11-20T08:05:59Z"),
            }),
            ..node(Ok(name), NodeKind::File, id)
        }
    }

    #[test]
    fn short_listing_sorts_marks_folders_and_hides_drafts() {
        let mut draft = file("partial.bin", "l4");
        draft.state = NodeState::Draft;
        draft.revision = None;
        let entries = vec![
            file("b.txt", "l1"),
            node(Err(NameError::Empty), NodeKind::File, "l2"),
            node(Ok("Archive"), NodeKind::Folder, "l3"),
            draft,
            file("a.txt", "l5"),
        ];

        let listing = render_listing(entries, false);

        assert_eq!(
            listing.lines,
            ["Archive/", "a.txt", "b.txt", UNREADABLE_NAME]
        );
        assert_eq!(listing.warnings, ["entry l2: the decrypted name is empty"]);
    }

    #[test]
    fn long_listing_shows_every_column() {
        let mut forged = file("forged.txt", "l2");
        forged.signatures.name = Some(VerificationResult::NoKey);
        let mut draft = file("partial.bin", "l4");
        draft.state = NodeState::Draft;
        draft.revision = None;
        draft.attributes = Ok(Attributes::default());
        let entries = vec![
            file("report.pdf", "l1"),
            forged,
            node(Ok("Docs"), NodeKind::Folder, "l3"),
            draft,
        ];

        let listing = render_listing(entries, true);

        assert_eq!(
            listing.lines,
            [
                "TYPE    SIZE  MODIFIED (UTC)    SHA-1                                     REVISION  SIGNATURE            NAME",
                "folder     -  -                 -                                         -         valid                Docs/",
                "file    1234  2026-11-20 08:05  a9993e364706816aba3e25717850c26c9cd0d89d  rev-l2    name unknown signer  forged.txt",
                "file       ?  -                 -                                         -         valid                partial.bin  (draft: upload not finished)",
                "file    1234  2026-11-20 08:05  a9993e364706816aba3e25717850c26c9cd0d89d  rev-l1    valid                report.pdf",
            ]
        );
        assert!(listing.warnings.is_empty());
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
