//! The commands that talk to the daemon: `status`, `filestatus`, `pause`, `resume`, `start`,
//! `stop`, `reset`, `exclude`. A daemon that does not run is `Not running`, exit code 3. And
//! `log`, which reads the state database whether or not the daemon runs.

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use pdrive_engine::guards::DeletionAllowance;

use crate::exclude::{AddExclusionsError, ListExclusionsError, RemoveExclusionsError};
use crate::ipc::{
    self, Client, ConnectError, ExclusionsView, FileState, FileView, NoRuntimeDir, PauseState,
    Reply, Request, StatusState, StatusView,
};
use crate::local::fs::{DiskFs, OpenDiskFsError};
use crate::local::trash::NoDataHome;
use crate::state::{
    AuditCause, AuditEntry, AuditEvent, LoadSettingsError, OpenReaderError, OpenStateError,
    StateDb, StateReader,
};
use crate::sync::exclusion::ResumeError;
use crate::{
    Environment, Exit, NOT_SET_UP, OpenStateDbError, RESET_DONE, RunError, fail, local_time,
    reset_state,
};

/// The unit `pdrive start` and `stop` drive (`packaging/pdrive.service`).
const UNIT: &str = "pdrive.service";

/// Problems listed under the headline; `--json` has them all.
const PROBLEMS_SHOWN: usize = 10;

/// How long `start` waits for the daemon to answer, and `stop` for it to be gone (systemd gives
/// it 30 s to stop).
const START_PATIENCE: Duration = Duration::from_secs(30);
const STOP_PATIENCE: Duration = Duration::from_secs(40);

const NOT_RUNNING: &str = "pdrive isn't running!";

fn out(stream: &mut impl Write, text: &str) -> Result<(), RunError> {
    writeln!(stream, "{text}").map_err(RunError::Output)
}

#[derive(Debug, thiserror::Error)]
enum ReachDaemonError {
    #[error(transparent)]
    NoRuntimeDir(NoRuntimeDir),
    #[error(transparent)]
    Connect(ConnectError),
}

/// A connection to the daemon; `Ok(None)` if it does not run.
fn reach_daemon(environment: &Environment) -> Result<Option<Client>, ReachDaemonError> {
    let socket = ipc::socket_path(environment.runtime_dir.as_deref())
        .map_err(ReachDaemonError::NoRuntimeDir)?;
    match Client::connect(&socket) {
        Ok(client) => Ok(Some(client)),
        Err(ConnectError::NotRunning) => Ok(None),
        Err(error) => Err(ReachDaemonError::Connect(error)),
    }
}

#[derive(Debug, thiserror::Error)]
enum AskDaemonError {
    #[error(transparent)]
    Reach(ReachDaemonError),
    #[error(transparent)]
    Exchange(ipc::AskError),
    /// The daemon's own answer, as it said it.
    #[error("{0}")]
    Refused(String),
}

/// One request, one reply; `Ok(None)` if the daemon does not run.
fn ask(environment: &Environment, request: &Request) -> Result<Option<Reply>, AskDaemonError> {
    let Some(mut client) = reach_daemon(environment).map_err(AskDaemonError::Reach)? else {
        return Ok(None);
    };
    match client.ask(request) {
        Ok(Reply::Error { message }) => Err(AskDaemonError::Refused(message)),
        Ok(reply) => Ok(Some(reply)),
        Err(error) => Err(AskDaemonError::Exchange(error)),
    }
}

fn unexpected(reply: &Reply) -> String {
    format!("Error: unexpected reply from the daemon: {reply:?}")
}

/// How `pdrive status` and `filestatus` print what they show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rendering {
    /// For a person: [`render_status`].
    Text,
    /// One JSON value on one line (`--json`).
    Json,
}

/// `pdrive status` as text: the headline, then why it is offline, then the problems of the last
/// run, indented.
pub(crate) fn render_status(view: &StatusView) -> String {
    let mut lines = vec![view.text.clone()];
    if view.state == StatusState::Offline
        && let Some(reason) = &view.reason
    {
        lines.push(format!("  {reason}"));
    }
    for problem in view.problems.iter().take(PROBLEMS_SHOWN) {
        lines.push(format!("  {}", problem.problem));
    }
    if view.problems.len() > PROBLEMS_SHOWN {
        lines.push(format!(
            "  … and {} more (pdrive status --json lists them all)",
            view.problems.len() - PROBLEMS_SHOWN
        ));
    }
    lines.join("\n")
}

pub(crate) fn json_line(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(|error| {
        // Still one JSON object on one line, its text escaped: the reader of `--json` reads
        // nothing else.
        let mut object = serde_json::Map::new();
        object.insert(
            "error".to_owned(),
            serde_json::Value::String(error.to_string()),
        );
        serde_json::Value::Object(object).to_string()
    })
}

pub fn status(
    rendering: Rendering,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let (view, exit) = match ask(environment, &Request::Status) {
        Ok(Some(Reply::Status(view))) => (view, Exit::Success),
        Ok(None) => (StatusView::not_running(), Exit::NotRunning),
        Ok(Some(reply)) => return fail(stderr, &unexpected(&reply)),
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    match rendering {
        Rendering::Json => out(stdout, &json_line(&view))?,
        Rendering::Text => out(stdout, &render_status(&view))?,
    }
    Ok(exit)
}

/// `pdrive filestatus` lines: the names and their colon padded to the longest.
fn render_files(shown: &[(String, String)]) -> String {
    let width = shown
        .iter()
        .map(|(path, _)| path.chars().count() + 1)
        .max()
        .unwrap_or(0);
    shown
        .iter()
        .map(|(path, text)| format!("{:<width$} {text}", format!("{path}:")))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn filestatus(
    rendering: Rendering,
    paths: &[PathBuf],
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let asked: Vec<PathBuf> = if paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        paths.to_vec()
    };
    // Each path as the user typed it, and as the daemon is asked (absolute; not UTF-8: never
    // synced, answered here).
    let mut sent: Vec<String> = Vec::new();
    let mut lines: Vec<Option<FileView>> = Vec::new();
    for path in &asked {
        let absolute = match std::path::absolute(path) {
            Ok(absolute) => absolute,
            Err(error) => return fail(stderr, &format!("Error: {}: {error}", path.display())),
        };
        match absolute.into_os_string().into_string() {
            Ok(text) => {
                sent.push(text);
                lines.push(None);
            }
            Err(_) => lines.push(Some(FileView {
                path: path.to_string_lossy().into_owned(),
                state: FileState::Unsyncable,
                text: "unsyncable (its name is not valid UTF-8)".to_owned(),
            })),
        }
    }
    let files = match ask(environment, &Request::Filestatus { paths: sent }) {
        Ok(Some(Reply::Files(files))) => files,
        Ok(None) => {
            out(stdout, NOT_RUNNING)?;
            return Ok(Exit::NotRunning);
        }
        Ok(Some(reply)) => return fail(stderr, &unexpected(&reply)),
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let mut answers = files.into_iter();
    let views: Vec<FileView> = asked
        .iter()
        .zip(lines)
        .map(|(path, local)| {
            let shown = path.to_string_lossy().into_owned();
            match local.or_else(|| answers.next()) {
                Some(view) => FileView {
                    path: shown,
                    ..view
                },
                None => FileView {
                    path: shown,
                    state: FileState::Unknown,
                    text: "unknown (the daemon did not answer for it)".to_owned(),
                },
            }
        })
        .collect();
    match rendering {
        Rendering::Json => out(stdout, &json_line(&views))?,
        Rendering::Text => {
            let shown: Vec<(String, String)> = views
                .into_iter()
                .map(|view| (view.path, view.text))
                .collect();
            out(stdout, &render_files(&shown))?;
        }
    }
    Ok(Exit::Success)
}

pub fn pause(
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    match ask(environment, &Request::Pause) {
        Ok(Some(Reply::Paused {
            already: PauseState::Paused,
        })) => out(stdout, "Already paused.")?,
        Ok(Some(Reply::Paused {
            already: PauseState::Running,
        })) => out(
            stdout,
            "Paused (a transfer in progress finishes first). Run `pdrive resume` to sync again.",
        )?,
        Ok(None) => {
            out(stdout, NOT_RUNNING)?;
            return Ok(Exit::NotRunning);
        }
        Ok(Some(reply)) => return fail(stderr, &unexpected(&reply)),
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    }
    Ok(Exit::Success)
}

pub fn resume(
    allow_deletions: DeletionAllowance,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let (was_paused, confirmed) = match ask(environment, &Request::Resume { allow_deletions }) {
        Ok(Some(Reply::Resumed {
            was_paused,
            deletions_confirmed,
        })) => (was_paused, deletions_confirmed),
        Ok(None) => {
            out(stdout, NOT_RUNNING)?;
            return Ok(Exit::NotRunning);
        }
        Ok(Some(reply)) => return fail(stderr, &unexpected(&reply)),
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    out(
        stdout,
        match was_paused {
            PauseState::Paused => "Resumed.",
            PauseState::Running => "Not paused.",
        },
    )?;
    match (allow_deletions, confirmed) {
        (DeletionAllowance::AskFirst, _) => {}
        (DeletionAllowance::Confirmed, 0) => {
            out(stdout, "No deletions are waiting for confirmation.")?;
        }
        (DeletionAllowance::Confirmed, 1) => out(
            stdout,
            "The deletion held is confirmed: it goes to the trash on the other side.",
        )?,
        (DeletionAllowance::Confirmed, count) => out(
            stdout,
            &format!(
                "The {count} deletions held are confirmed: they go to the trash on the other side."
            ),
        )?,
    }
    Ok(Exit::Success)
}

#[derive(Debug, thiserror::Error)]
#[error("PDRIVE_SYSTEMCTL is only for the tests, against a server on the loopback")]
struct SystemctlError;

/// The program that drives systemd: `systemctl`, or the tests' stand-in.
fn systemctl(environment: &Environment) -> Result<OsString, SystemctlError> {
    match &environment.systemctl {
        None => Ok(OsString::from("systemctl")),
        Some(_) if environment.api_url.is_none() => Err(SystemctlError),
        Some(program) => Ok(program.clone()),
    }
}

/// What `pdrive start` and `stop` ask of systemd.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnitAction {
    Start,
    Stop,
}

impl std::fmt::Display for UnitAction {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Start => "start",
            Self::Stop => "stop",
        })
    }
}

#[derive(Debug, thiserror::Error)]
enum DriveUnitError {
    #[error(transparent)]
    Systemctl(SystemctlError),
    #[error("cannot run {} --user {action} {UNIT}: {source}", .program.display())]
    Run {
        program: PathBuf,
        action: UnitAction,
        #[source]
        source: std::io::Error,
    },
    #[error("systemctl --user {action} {UNIT} failed ({status}){said}")]
    Failed {
        action: UnitAction,
        status: std::process::ExitStatus,
        /// What it said on its standard error, trimmed, after `: `; empty if nothing.
        said: String,
    },
}

/// `systemctl --user <action> pdrive.service`.
fn drive_unit(environment: &Environment, action: UnitAction) -> Result<(), DriveUnitError> {
    let program = systemctl(environment).map_err(DriveUnitError::Systemctl)?;
    let output = std::process::Command::new(&program)
        .args(["--user", &action.to_string(), UNIT])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|source| DriveUnitError::Run {
            program: PathBuf::from(&program),
            action,
            source,
        })?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(DriveUnitError::Failed {
        action,
        status: output.status,
        said: match said.trim() {
            "" => String::new(),
            said => format!(": {said}"),
        },
    })
}

/// Whether the daemon answers on its socket now.
fn answers(environment: &Environment) -> bool {
    matches!(
        ask(environment, &Request::Status),
        Ok(Some(Reply::Status(_)))
    )
}

pub fn start(
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    match reach_daemon(environment) {
        Ok(Some(_)) => {
            out(stdout, "pdrive is already running!")?;
            return Ok(Exit::Success);
        }
        Ok(None) => {}
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    }
    out(stdout, "Starting pdrive...")?;
    if let Err(error) = drive_unit(environment, UnitAction::Start) {
        return fail(stderr, &format!("Error: {error}"));
    }
    let deadline = Instant::now() + START_PATIENCE;
    while !answers(environment) {
        if Instant::now() > deadline {
            return fail(
                stderr,
                &format!(
                    "Error: {UNIT} was started, but the daemon does not answer (see `journalctl \
                     --user -u pdrive`)"
                ),
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    out(stdout, "Done!")?;
    Ok(Exit::Success)
}

pub fn stop(
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    match reach_daemon(environment) {
        Ok(Some(_)) => {}
        Ok(None) => {
            out(stdout, NOT_RUNNING)?;
            return Ok(Exit::Success);
        }
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    }
    if let Err(error) = drive_unit(environment, UnitAction::Stop) {
        return fail(stderr, &format!("Error: {error}"));
    }
    let deadline = Instant::now() + STOP_PATIENCE;
    loop {
        match reach_daemon(environment) {
            Ok(None) => break,
            Ok(Some(_)) if Instant::now() > deadline => {
                return fail(
                    stderr,
                    "Error: the daemon still answers (was it started outside systemd?)",
                );
            }
            Ok(Some(_)) => std::thread::sleep(Duration::from_millis(100)),
            Err(error) => return fail(stderr, &format!("Error: {error}")),
        }
    }
    out(stdout, "pdrive daemon stopped.")?;
    Ok(Exit::Success)
}

/// The name of a database set aside: the local time of `unix` in `zone`, `2026-11-28-031500`.
fn stamp(unix: i64, zone: &local_time::Zone) -> String {
    zone.local_time(unix).map_or_else(
        || format!("unix-{unix}"),
        |time| {
            format!(
                "{:04}-{:02}-{:02}-{:02}{:02}{:02}",
                time.year(),
                time.month(),
                time.day(),
                time.hour(),
                time.minute(),
                time.second()
            )
        },
    )
}

pub fn reset(
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    // Running: the daemon resets between two actions, and syncs again at once.
    match ask(environment, &Request::Reset) {
        Ok(Some(Reply::Reset { message })) => {
            out(stdout, &message)?;
            return Ok(Exit::Success);
        }
        // Not running; or no socket can be found (`XDG_RUNTIME_DIR` unset or relative): the
        // database's lock still tells whether a daemon runs.
        Ok(None) | Err(AskDaemonError::Reach(ReachDaemonError::NoRuntimeDir(_))) => {}
        Ok(Some(reply)) => return fail(stderr, &unexpected(&reply)),
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    }
    let folder = match crate::state_folder(environment) {
        Ok(folder) => folder,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    match StateDb::open(&folder) {
        Ok(mut db) => {
            let settings = match db.load_settings() {
                Ok(Some(settings)) => settings,
                Ok(None) => {
                    return fail(
                        stderr,
                        "Not set up: nothing to reset (run `pdrive init --local <FOLDER> \
                         --remote <PATH>`).",
                    );
                }
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            };
            match reset_state(&mut db, &settings) {
                Ok(_) => out(stdout, RESET_DONE)?,
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            }
        }
        Err(
            OpenStateError::SchemaMismatch { .. }
            | OpenStateError::Damaged { .. }
            | OpenStateError::NotPdrive(_),
        ) => {
            let stamp = stamp(crate::unix_now(), &crate::system_zone());
            let (mut db, set_aside) = match StateDb::set_aside(&folder, &stamp) {
                Ok(done) => done,
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            };
            out(
                stdout,
                &format!(
                    "The state database could not be opened; it was moved to {} (nothing was \
                     deleted).",
                    set_aside.backup.display()
                ),
            )?;
            let Some(settings) = set_aside.settings else {
                out(
                    stdout,
                    "Its settings could not be read: run `pdrive init --local <FOLDER> --remote \
                     <PATH>` again (if the folder still has a .pdrive/root-id, remove that file \
                     first).",
                )?;
                return Ok(Exit::Success);
            };
            match reset_state(&mut db, &settings) {
                Ok(_) => out(stdout, RESET_DONE)?,
                Err(error) => return fail(stderr, &format!("Error: {error}")),
            }
        }
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    }
    Ok(Exit::Success)
}

/// Which `pdrive exclude`, with the folders it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExcludeCommand {
    List,
    Add(Vec<PathBuf>),
    Remove(Vec<PathBuf>),
}

/// `pdrive exclude` output: what is no longer excluded (`remove`), or the
/// excluded folders (`list`, `add`), relative to the synced folder.
fn render_exclusions(command: &ExcludeCommand, view: &ExclusionsView) -> String {
    let block = |title: &str, paths: &[String]| {
        std::iter::once(title.to_owned())
            .chain(paths.iter().cloned())
            .collect::<Vec<_>>()
            .join("\n")
    };
    match command {
        ExcludeCommand::Remove(_) if view.removed.is_empty() => String::new(),
        ExcludeCommand::Remove(_) => block("No longer excluded:", &view.removed),
        ExcludeCommand::List | ExcludeCommand::Add(_) if view.excluded.is_empty() => {
            "No directories are being excluded.".to_owned()
        }
        ExcludeCommand::List | ExcludeCommand::Add(_) => block("Excluded:", &view.excluded),
    }
}

#[derive(Debug, thiserror::Error)]
enum ExcludeHereError {
    #[error(transparent)]
    Open(OpenStateDbError),
    #[error("{NOT_SET_UP}")]
    NotSetUp,
    #[error(transparent)]
    Settings(LoadSettingsError),
    #[error(transparent)]
    List(ListExclusionsError),
    #[error(transparent)]
    Remove(RemoveExclusionsError),
    #[error(transparent)]
    DataHome(NoDataHome),
    /// The synced folder is not there: what stopped, and what to do ([`crate::root_problem`]).
    #[error("{0}")]
    LocalRootMissing(String),
    #[error(transparent)]
    Local(OpenDiskFsError),
    #[error(transparent)]
    Resume(ResumeError),
    #[error(transparent)]
    Add(AddExclusionsError),
}

impl ExcludeHereError {
    /// What the command prints.
    fn message(&self) -> String {
        match self {
            // Already a sentence of its own, with what to do.
            Self::NotSetUp => self.to_string(),
            Self::Open(_)
            | Self::Settings(_)
            | Self::List(_)
            | Self::Remove(_)
            | Self::DataHome(_)
            | Self::LocalRootMissing(_)
            | Self::Local(_)
            | Self::Resume(_)
            | Self::Add(_) => format!("Error: {self}"),
        }
    }
}

/// Without a daemon: on the state database directly (a daemon that runs holds its lock).
fn exclude_here(
    command: &ExcludeCommand,
    paths: &[String],
    environment: &Environment,
) -> Result<ExclusionsView, ExcludeHereError> {
    let mut db = crate::open_state(environment).map_err(ExcludeHereError::Open)?;
    let settings = db
        .load_settings()
        .map_err(ExcludeHereError::Settings)?
        .ok_or(ExcludeHereError::NotSetUp)?;
    match command {
        ExcludeCommand::List => {
            crate::exclude::list(&db, &settings).map_err(ExcludeHereError::List)
        }
        ExcludeCommand::Remove(_) => {
            crate::exclude::remove(&mut db, &settings, paths).map_err(ExcludeHereError::Remove)
        }
        ExcludeCommand::Add(_) => {
            let data_home = crate::local::trash::data_home(
                environment.data_home.as_deref(),
                environment.home.as_deref(),
            )
            .map_err(ExcludeHereError::DataHome)?;
            let mut local = match DiskFs::open(&settings.local_root, &data_home) {
                Ok(local) => local,
                Err(OpenDiskFsError::Root { source, .. })
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    return Err(ExcludeHereError::LocalRootMissing(crate::root_problem(
                        pdrive_engine::guards::RootProblem::LocalRootMissing,
                        &settings,
                    )));
                }
                Err(error) => return Err(ExcludeHereError::Local(error)),
            };
            let mut clock = crate::SystemClock {
                zone: crate::system_zone(),
                waited: Duration::ZERO,
            };
            let now = crate::sync::Clock::now(&mut clock);
            // An exclusion a stop left halfway is finished (or given up) first; the rest of the
            // journal is the next sync's (it hashes what the stopped run touched).
            crate::sync::exclusion::resume(&mut db, &mut local, now, &mut |_| {})
                .map_err(ExcludeHereError::Resume)?;
            crate::exclude::add(&mut db, &settings, &mut local, paths, now, &mut |_| {})
                .map_err(ExcludeHereError::Add)
        }
    }
}

pub fn exclude(
    command: &ExcludeCommand,
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let paths: &[PathBuf] = match command {
        ExcludeCommand::List => &[],
        ExcludeCommand::Add(paths) | ExcludeCommand::Remove(paths) => paths,
    };
    let mut refused: Vec<String> = Vec::new();
    let mut sent: Vec<String> = Vec::new();
    for path in paths {
        let absolute = match std::path::absolute(path) {
            Ok(absolute) => absolute,
            Err(error) => return fail(stderr, &format!("Error: {}: {error}", path.display())),
        };
        match absolute.into_os_string().into_string() {
            Ok(text) => sent.push(text),
            Err(_) => refused.push(format!(
                "{}: its name is not valid UTF-8, it is not synced",
                path.display()
            )),
        }
    }
    let request = match command {
        ExcludeCommand::List => Request::ExcludeList,
        ExcludeCommand::Add(_) => Request::ExcludeAdd {
            paths: sent.clone(),
        },
        ExcludeCommand::Remove(_) => Request::ExcludeRemove {
            paths: sent.clone(),
        },
    };
    let view = match ask(environment, &request) {
        Ok(Some(Reply::Exclusions(view))) => view,
        Ok(Some(reply)) => return fail(stderr, &unexpected(&reply)),
        // Not running; or no socket can be found (`XDG_RUNTIME_DIR` unset or relative): the
        // database's lock still tells whether a daemon runs.
        Ok(None) | Err(AskDaemonError::Reach(ReachDaemonError::NoRuntimeDir(_))) => {
            match exclude_here(command, &sent, environment) {
                Ok(view) => view,
                Err(error) => return fail(stderr, &error.message()),
            }
        }
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    refused.extend(view.refused.iter().cloned());
    for refusal in &refused {
        writeln!(stderr, "{refusal}").map_err(RunError::Output)?;
    }
    let shown = render_exclusions(command, &view);
    if !shown.is_empty() {
        out(stdout, &shown)?;
    }
    Ok(if refused.is_empty() {
        Exit::Success
    } else {
        Exit::Failure
    })
}

/// `bytes` (a name from the disk or from another device) as text a terminal shows as it is, on
/// one line: control characters (escape sequences start with one, line breaks forge lines), the
/// Unicode line and paragraph separators, bidirectional formatting characters (they make a terminal show text in another order) and
/// bytes that are not UTF-8 are escaped, and so is a backslash, so that no escape can be forged.
fn printable(bytes: &[u8]) -> String {
    let mut shown = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for character in chunk.valid().chars() {
            match character {
                '\\' => shown.push_str("\\\\"),
                // Bidirectional formatting, then the line and paragraph separators (not controls,
                // but some viewers break lines there).
                '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{2028}'
                | '\u{2029}' => shown.extend(character.escape_unicode()),
                control if control.is_control() => shown.extend(control.escape_debug()),
                other => shown.push(other),
            }
        }
        // Only bytes from 0x80 up are ever invalid, which this writes `\xNN`.
        shown.extend(
            chunk
                .invalid()
                .iter()
                .flat_map(|byte| std::ascii::escape_default(*byte))
                .map(char::from),
        );
    }
    shown
}

/// One line of `pdrive log`: when (local time), what happened to which path (relative to the
/// synced folder), where it went, and why.
fn audit_line(entry: &AuditEntry, zone: &local_time::Zone) -> String {
    let when = zone.local_time(entry.at.0).map_or_else(
        || format!("unix time {}", entry.at.0),
        |time| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                time.year(),
                time.month(),
                time.day(),
                time.hour(),
                time.minute(),
                time.second()
            )
        },
    );
    let subject = printable(entry.subject.as_os_str().as_bytes());
    let what = match &entry.event {
        AuditEvent::TrashedLocally { trashed_as } => format!(
            "Trashed here: {subject}, in the trash as {}",
            printable(trashed_as.as_os_str().as_bytes())
        ),
        AuditEvent::TrashedRemotely => format!("Trashed in Proton Drive: {subject}"),
        AuditEvent::ConflictCopy { copy } => format!(
            "Set aside as a conflicted copy: {subject}, now {}",
            printable(copy.to_string().as_bytes())
        ),
    };
    let cause = match entry.cause {
        AuditCause::DeletedRemotely => "deleted in Proton Drive",
        AuditCause::DeletedLocally => "deleted here",
        AuditCause::EditConflict => "changed on both sides",
        AuditCause::EditedDuringDownload => "edited here while its new version downloaded",
        AuditCause::LeftByInterruptedReplacement => "left by an interrupted download",
        AuditCause::Excluded => "excluded from the sync; it stays in Proton Drive",
    };
    format!("{when}  {what} ({cause})")
}

/// `pdrive log`: what pdrive trashed or set aside, oldest first. Read-only, without the
/// database's lock: the same whether or not the daemon runs, and it never holds the daemon up.
pub fn log(
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    let folder = match crate::state_folder(environment) {
        Ok(folder) => folder,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    let reader = match StateReader::open(&folder) {
        Ok(reader) => reader,
        Err(OpenReaderError::Missing(_)) => return fail(stderr, NOT_SET_UP),
        Err(error @ (OpenReaderError::Open { .. } | OpenReaderError::NotCurrent(_))) => {
            return fail(stderr, &format!("Error: {error}"));
        }
    };
    match reader.load_settings() {
        Ok(Some(_)) => {}
        Ok(None) => return fail(stderr, NOT_SET_UP),
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    }
    let entries = match reader.load_audit() {
        Ok(entries) => entries,
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    };
    if entries.is_empty() {
        out(
            stdout,
            "Nothing was trashed or set aside in the last 90 days.",
        )?;
    } else {
        let zone = crate::system_zone();
        for entry in &entries {
            out(stdout, &audit_line(entry, &zone))?;
        }
    }
    Ok(Exit::Success)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::ProblemView;

    fn view(state: StatusState, text: &str, reason: Option<&str>, problems: usize) -> StatusView {
        StatusView {
            state,
            text: text.to_owned(),
            reason: reason.map(str::to_owned),
            syncing: 0,
            held_deletions: 0,
            problems: (0..problems)
                .map(|index| ProblemView {
                    path: Some(format!("f{index}")),
                    problem: format!("f{index}: unsyncable (why)"),
                })
                .collect(),
            local_root: None,
            in_progress: Vec::new(),
        }
    }

    #[test]
    fn the_status_is_its_headline_then_its_details() {
        assert_eq!(
            render_status(&view(StatusState::UpToDate, "Up to date", None, 0)),
            "Up to date"
        );
        assert_eq!(
            render_status(&view(
                StatusState::Offline,
                "Offline",
                Some("connection refused"),
                0
            )),
            "Offline\n  connection refused"
        );
        assert_eq!(
            render_status(&view(
                StatusState::Error,
                "Error: disk full",
                Some("disk full"),
                0
            )),
            "Error: disk full"
        );
        assert_eq!(
            render_status(&view(
                StatusState::Incomplete,
                "Synced, except 2 problems",
                None,
                2
            )),
            "Synced, except 2 problems\n  f0: unsyncable (why)\n  f1: unsyncable (why)"
        );
        let many = render_status(&view(
            StatusState::Incomplete,
            "Synced, except 12 problems",
            None,
            12,
        ));
        assert_eq!(many.lines().count(), 12);
        assert!(many.ends_with("  … and 2 more (pdrive status --json lists them all)"));
    }

    #[test]
    fn file_states_are_aligned_on_the_longest_path() {
        let shown = [
            ("a.txt".to_owned(), "up to date".to_owned()),
            ("docs/long-name.pdf".to_owned(), "syncing".to_owned()),
            ("é".to_owned(), "unwatched".to_owned()),
        ];
        assert_eq!(
            render_files(&shown),
            "a.txt:              up to date\n\
             docs/long-name.pdf: syncing\n\
             é:                  unwatched"
        );
    }

    #[test]
    fn exclusions_are_printed_as_titled_lists_of_relative_paths() {
        let view = |excluded: &[&str], removed: &[&str]| ExclusionsView {
            excluded: excluded.iter().map(|path| (*path).to_owned()).collect(),
            removed: removed.iter().map(|path| (*path).to_owned()).collect(),
            refused: Vec::new(),
        };
        assert_eq!(
            render_exclusions(&ExcludeCommand::List, &view(&[], &[])),
            "No directories are being excluded."
        );
        assert_eq!(
            render_exclusions(&ExcludeCommand::Add(Vec::new()), &view(&["a", "b/c"], &[])),
            "Excluded:\na\nb/c"
        );
        assert_eq!(
            render_exclusions(&ExcludeCommand::Remove(Vec::new()), &view(&["b/c"], &["a"])),
            "No longer excluded:\na"
        );
        assert_eq!(
            render_exclusions(&ExcludeCommand::Remove(Vec::new()), &view(&["b/c"], &[])),
            ""
        );
    }

    #[test]
    fn the_systemctl_stand_in_is_for_the_tests_only() {
        let environment = Environment {
            systemctl: Some(OsString::from("/tmp/fake")),
            ..Environment::default()
        };
        assert!(systemctl(&environment).is_err());
        let tests = Environment {
            api_url: Some(OsString::from("http://127.0.0.1:1/")),
            ..environment
        };
        assert_eq!(systemctl(&tests).unwrap(), OsString::from("/tmp/fake"));
        assert_eq!(
            systemctl(&Environment::default()).unwrap(),
            OsString::from("systemctl")
        );
    }

    /// What cannot be encoded, with a reason that has quotes and a line break in it.
    struct Unencodable;

    impl serde::Serialize for Unencodable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom(
                "a \"quoted\" reason\non two lines",
            ))
        }
    }

    #[test]
    fn what_cannot_be_encoded_is_still_one_line_of_valid_json() {
        let line = json_line(&Unencodable);
        assert!(!line.contains('\n'), "{line}");
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["error"], "a \"quoted\" reason\non two lines");
    }

    #[test]
    fn a_name_is_printed_on_one_line_with_nothing_a_terminal_would_obey() {
        assert_eq!(printable("notes été.txt".as_bytes()), "notes été.txt");
        assert_eq!(
            printable(b"a\x1b[2J\nforged line\r\tb"),
            r"a\u{1b}[2J\nforged line\r\tb"
        );
        assert_eq!(printable("gpj\u{202E}.exe".as_bytes()), r"gpj\u{202e}.exe");
        assert_eq!(printable(b"not \xff utf-8"), r"not \xff utf-8");
        assert_eq!(
            printable("a\u{2028}b\u{2029}c".as_bytes()),
            r"a\u{2028}b\u{2029}c"
        );
        // A name that spells an escape is not mistaken for one.
        assert_eq!(printable(br"a\u{1b}"), r"a\\u{1b}");
    }

    #[test]
    fn an_audit_line_says_when_what_where_and_why() {
        let zone = local_time::Zone::utc();
        let path = |text: &str| {
            pdrive_engine::LocalPath::new(
                text.split('/')
                    .map(|name| pdrive_engine::NodeName::new(name.to_owned()).unwrap())
                    .collect(),
            )
            .unwrap()
        };
        let line = |event: AuditEvent, cause: AuditCause| {
            audit_line(
                &AuditEntry {
                    at: crate::state::UnixSeconds(1_764_299_700),
                    subject: PathBuf::from("docs/notes.txt"),
                    event,
                    cause,
                },
                &zone,
            )
        };
        assert_eq!(
            line(
                AuditEvent::TrashedLocally {
                    trashed_as: PathBuf::from("/home/u/.local/share/Trash/files/notes.txt"),
                },
                AuditCause::DeletedRemotely
            ),
            "2025-11-28 03:15:00  Trashed here: docs/notes.txt, in the trash as \
             /home/u/.local/share/Trash/files/notes.txt (deleted in Proton Drive)"
        );
        assert_eq!(
            line(AuditEvent::TrashedRemotely, AuditCause::DeletedLocally),
            "2025-11-28 03:15:00  Trashed in Proton Drive: docs/notes.txt (deleted here)"
        );
        assert_eq!(
            line(
                AuditEvent::ConflictCopy {
                    copy: path("docs/notes (conflicted copy).txt"),
                },
                AuditCause::EditConflict
            ),
            "2025-11-28 03:15:00  Set aside as a conflicted copy: docs/notes.txt, now \
             docs/notes (conflicted copy).txt (changed on both sides)"
        );
        // Every name on the line is escaped, the destinations too.
        assert_eq!(
            line(
                AuditEvent::TrashedLocally {
                    trashed_as: PathBuf::from("/trash/files/a\x1b[2J\nb"),
                },
                AuditCause::DeletedRemotely
            ),
            r"2025-11-28 03:15:00  Trashed here: docs/notes.txt, in the trash as /trash/files/a\u{1b}[2J\nb (deleted in Proton Drive)"
        );
        assert_eq!(
            line(
                AuditEvent::ConflictCopy {
                    copy: path("docs/a\x1b[2J\nb"),
                },
                AuditCause::EditConflict
            ),
            r"2025-11-28 03:15:00  Set aside as a conflicted copy: docs/notes.txt, now docs/a\u{1b}[2J\nb (changed on both sides)"
        );
        for (cause, why) in [
            (
                AuditCause::EditedDuringDownload,
                "edited here while its new version downloaded",
            ),
            (
                AuditCause::LeftByInterruptedReplacement,
                "left by an interrupted download",
            ),
            (
                AuditCause::Excluded,
                "excluded from the sync; it stays in Proton Drive",
            ),
        ] {
            assert!(
                line(AuditEvent::TrashedRemotely, cause).ends_with(&format!("({why})")),
                "{cause:?}"
            );
        }
    }

    #[test]
    fn a_database_set_aside_is_named_by_the_local_time() {
        let zone = local_time::Zone::utc();
        assert_eq!(stamp(1_764_299_700, &zone), "2025-11-28-031500");
        assert_eq!(stamp(i64::MAX, &zone), format!("unix-{}", i64::MAX));
    }
}
