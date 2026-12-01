//! The commands that talk to the daemon (ARCHITECTURE § 11, ticket 018): `status`, `filestatus`,
//! `pause`, `resume`, `start`, `stop`, `reset`, `exclude` (ticket 019). Their output follows `dropbox`'s
//! (`Up to date`, `Syncing 3 files`, `path: up to date`, `Starting pdrive...` / `Done!`); a daemon
//! that does not run is `Not running`, exit code 3.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::ipc::{
    self, Client, ConnectError, ExclusionsView, FileView, Reply, Request, StatusState, StatusView,
};
use crate::local::fs::{DiskFs, OpenDiskFsError};
use crate::state::{OpenStateError, StateDb};
use crate::{Environment, Exit, RESET_DONE, RunError, fail, local_time, reset_state};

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

/// A connection to the daemon; `Ok(None)` if it does not run.
fn connect(environment: &Environment) -> Result<Option<Client>, String> {
    let socket = ipc::socket_path(environment.runtime_dir.as_deref())
        .map_err(|error| format!("Error: {error}"))?;
    match Client::connect(&socket) {
        Ok(client) => Ok(Some(client)),
        Err(ConnectError::NotRunning) => Ok(None),
        Err(error) => Err(format!("Error: {error}")),
    }
}

/// One request, one reply; `Ok(None)` if the daemon does not run.
fn ask(environment: &Environment, request: &Request) -> Result<Option<Reply>, String> {
    let Some(mut client) = connect(environment)? else {
        return Ok(None);
    };
    match client.ask(request) {
        Ok(Reply::Error { message }) => Err(format!("Error: {message}")),
        Ok(reply) => Ok(Some(reply)),
        Err(error) => Err(format!("Error: {error}")),
    }
}

fn unexpected(reply: &Reply) -> String {
    format!("Error: unexpected reply from the daemon: {reply:?}")
}

/// How `pdrive status` prints the status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rendering {
    /// For a person: [`render_status`].
    Text,
    /// One JSON object on one line (`--json`).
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
    serde_json::to_string(value).unwrap_or_else(|error| format!("{{\"error\":\"{error}\"}}"))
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
        Err(message) => return fail(stderr, &message),
    };
    match rendering {
        Rendering::Json => out(stdout, &json_line(&view))?,
        Rendering::Text => out(stdout, &render_status(&view))?,
    }
    Ok(exit)
}

/// `pdrive filestatus` lines, aligned as `dropbox filestatus` aligns them: the names and their
/// colon padded to the longest.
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
    json: bool,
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
                state: "unsyncable".to_owned(),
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
        Err(message) => return fail(stderr, &message),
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
                    state: "unknown".to_owned(),
                    text: "unknown (the daemon did not answer for it)".to_owned(),
                },
            }
        })
        .collect();
    if json {
        out(stdout, &json_line(&views))?;
    } else {
        let shown: Vec<(String, String)> = views
            .into_iter()
            .map(|view| (view.path, view.text))
            .collect();
        out(stdout, &render_files(&shown))?;
    }
    Ok(Exit::Success)
}

pub fn pause(
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
    match ask(environment, &Request::Pause) {
        Ok(Some(Reply::Paused { already: true })) => out(stdout, "Already paused.")?,
        Ok(Some(Reply::Paused { already: false })) => out(
            stdout,
            "Paused (a transfer in progress finishes first). Run `pdrive resume` to sync again.",
        )?,
        Ok(None) => {
            out(stdout, NOT_RUNNING)?;
            return Ok(Exit::NotRunning);
        }
        Ok(Some(reply)) => return fail(stderr, &unexpected(&reply)),
        Err(message) => return fail(stderr, &message),
    }
    Ok(Exit::Success)
}

pub fn resume(
    allow_deletions: bool,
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
        Err(message) => return fail(stderr, &message),
    };
    out(
        stdout,
        if was_paused {
            "Resumed."
        } else {
            "Not paused."
        },
    )?;
    match (allow_deletions, confirmed) {
        (false, _) => {}
        (true, 0) => out(stdout, "No deletions are waiting for confirmation.")?,
        (true, 1) => out(
            stdout,
            "The deletion held is confirmed: it goes to the trash on the other side.",
        )?,
        (true, count) => out(
            stdout,
            &format!(
                "The {count} deletions held are confirmed: they go to the trash on the other side."
            ),
        )?,
    }
    Ok(Exit::Success)
}

/// The program that drives systemd: `systemctl`, or the tests' stand-in.
fn systemctl(environment: &Environment) -> Result<OsString, String> {
    match &environment.systemctl {
        None => Ok(OsString::from("systemctl")),
        Some(_) if environment.api_url.is_none() => Err(
            "Error: PDRIVE_SYSTEMCTL is only for the tests, against a server on the loopback"
                .to_owned(),
        ),
        Some(program) => Ok(program.clone()),
    }
}

/// `systemctl --user <action> pdrive.service`; `Err` is the message for the user.
fn drive_unit(environment: &Environment, action: &str) -> Result<(), String> {
    let program = systemctl(environment)?;
    let output = std::process::Command::new(&program)
        .args(["--user", action, UNIT])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| {
            format!(
                "Error: cannot run {} --user {action} {UNIT}: {error}",
                Path::new(&program).display()
            )
        })?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "Error: systemctl --user {action} {UNIT} failed ({}){}{}",
        output.status,
        if said.trim().is_empty() { "" } else { ": " },
        said.trim()
    ))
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
    match connect(environment) {
        Ok(Some(_)) => {
            out(stdout, "pdrive is already running!")?;
            return Ok(Exit::Success);
        }
        Ok(None) => {}
        Err(message) => return fail(stderr, &message),
    }
    out(stdout, "Starting pdrive...")?;
    if let Err(message) = drive_unit(environment, "start") {
        return fail(stderr, &message);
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
    match connect(environment) {
        Ok(Some(_)) => {}
        Ok(None) => {
            out(stdout, NOT_RUNNING)?;
            return Ok(Exit::Success);
        }
        Err(message) => return fail(stderr, &message),
    }
    if let Err(message) = drive_unit(environment, "stop") {
        return fail(stderr, &message);
    }
    let deadline = Instant::now() + STOP_PATIENCE;
    loop {
        match connect(environment) {
            Ok(None) => break,
            Ok(Some(_)) if Instant::now() > deadline => {
                return fail(
                    stderr,
                    "Error: the daemon still answers (was it started outside systemd?)",
                );
            }
            Ok(Some(_)) => std::thread::sleep(Duration::from_millis(100)),
            Err(message) => return fail(stderr, &message),
        }
    }
    out(stdout, "pdrive daemon stopped.")?;
    Ok(Exit::Success)
}

/// The name of a database set aside: the local time, `2026-11-28-031500`.
fn stamp() -> String {
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(0));
    let zone = std::fs::read(local_time::SYSTEM_ZONE_FILE)
        .ok()
        .and_then(|bytes| local_time::Zone::from_tzif(&bytes))
        .unwrap_or_else(local_time::Zone::utc);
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
        Ok(None) => {}
        Ok(Some(reply)) => return fail(stderr, &unexpected(&reply)),
        // Without XDG_RUNTIME_DIR the socket cannot be found: the database's lock still tells
        // whether a daemon runs.
        Err(_) if environment.runtime_dir.is_none() => {}
        Err(message) => return fail(stderr, &message),
    }
    let folder = match crate::state_folder(environment) {
        Ok(folder) => folder,
        Err(message) => return fail(stderr, &message),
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
                Err(message) => return fail(stderr, &format!("Error: {message}")),
            }
        }
        Err(
            OpenStateError::SchemaMismatch { .. }
            | OpenStateError::Damaged { .. }
            | OpenStateError::NotPdrive(_),
        ) => {
            let (mut db, set_aside) = match StateDb::set_aside(&folder, &stamp()) {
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
                Err(message) => return fail(stderr, &format!("Error: {message}")),
            }
        }
        Err(error) => return fail(stderr, &format!("Error: {error}")),
    }
    Ok(Exit::Success)
}

/// Which `pdrive exclude`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExcludeCommand {
    List,
    Add,
    Remove,
}

/// `pdrive exclude` as `dropbox exclude` prints it: what is no longer excluded (`remove`), or the
/// excluded folders (`list`, `add`), relative to the synced folder.
fn render_exclusions(command: ExcludeCommand, view: &ExclusionsView) -> String {
    let block = |title: &str, paths: &[String]| {
        std::iter::once(title.to_owned())
            .chain(paths.iter().cloned())
            .collect::<Vec<_>>()
            .join("\n")
    };
    match command {
        ExcludeCommand::Remove if view.removed.is_empty() => String::new(),
        ExcludeCommand::Remove => block("No longer excluded:", &view.removed),
        ExcludeCommand::List | ExcludeCommand::Add if view.excluded.is_empty() => {
            "No directories are being excluded.".to_owned()
        }
        ExcludeCommand::List | ExcludeCommand::Add => block("Excluded:", &view.excluded),
    }
}

/// Without a daemon: on the state database directly (a daemon that runs holds its lock).
fn exclude_here(
    command: ExcludeCommand,
    paths: &[String],
    environment: &Environment,
) -> Result<ExclusionsView, String> {
    let mut db = crate::open_state(environment)?;
    let settings = match db.load_settings() {
        Ok(Some(settings)) => settings,
        Ok(None) => {
            return Err(
                "Not set up: run `pdrive init --local <FOLDER> --remote <PATH>` first.".to_owned(),
            );
        }
        Err(error) => return Err(format!("Error: {error}")),
    };
    let error = |message: String| format!("Error: {message}");
    match command {
        ExcludeCommand::List => crate::exclude::list(&db, &settings).map_err(error),
        ExcludeCommand::Remove => crate::exclude::remove(&mut db, &settings, paths).map_err(error),
        ExcludeCommand::Add => {
            let data_home = crate::local::trash::data_home(
                environment.data_home.as_deref(),
                environment.home.as_deref(),
            )
            .map_err(|failure| error(failure.to_string()))?;
            let mut local = match DiskFs::open(&settings.local_root, &data_home) {
                Ok(local) => local,
                Err(OpenDiskFsError::Root { source, .. })
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    return Err(crate::root_problem_message(
                        pdrive_engine::guards::RootProblem::LocalRootMissing,
                        &settings,
                    ));
                }
                Err(failure) => return Err(error(failure.to_string())),
            };
            let zone = std::fs::read(local_time::SYSTEM_ZONE_FILE)
                .ok()
                .and_then(|bytes| local_time::Zone::from_tzif(&bytes))
                .unwrap_or_else(local_time::Zone::utc);
            let mut clock = crate::SystemClock {
                zone,
                waited: Duration::ZERO,
            };
            let now = crate::sync::Clock::now(&mut clock);
            // An exclusion a stop left halfway is finished (or given up) first; the rest of the
            // journal is the next sync's (it hashes what the stopped run touched).
            crate::sync::exclusion::resume(&mut db, &mut local, now, &mut |_| {})
                .map_err(|failure| error(failure.to_string()))?;
            crate::exclude::add(&mut db, &settings, &mut local, paths, now, &mut |_| {})
                .map_err(error)
        }
    }
}

pub fn exclude(
    command: ExcludeCommand,
    paths: &[PathBuf],
    environment: &Environment,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<Exit, RunError> {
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
        ExcludeCommand::Add => Request::ExcludeAdd {
            paths: sent.clone(),
        },
        ExcludeCommand::Remove => Request::ExcludeRemove {
            paths: sent.clone(),
        },
    };
    let here = |environment: &Environment| exclude_here(command, &sent, environment);
    let view = match ask(environment, &request) {
        Ok(Some(Reply::Exclusions(view))) => Ok(view),
        Ok(Some(reply)) => Err(unexpected(&reply)),
        Ok(None) => here(environment),
        // Without XDG_RUNTIME_DIR the socket cannot be found: the database's lock still tells
        // whether a daemon runs.
        Err(_) if environment.runtime_dir.is_none() => here(environment),
        Err(message) => Err(message),
    };
    let view = match view {
        Ok(view) => view,
        Err(message) => return fail(stderr, &message),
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
    fn file_states_are_aligned_like_dropbox_aligns_them() {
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
    fn exclusions_are_printed_like_dropbox_prints_them() {
        let view = |excluded: &[&str], removed: &[&str]| ExclusionsView {
            excluded: excluded.iter().map(|path| (*path).to_owned()).collect(),
            removed: removed.iter().map(|path| (*path).to_owned()).collect(),
            refused: Vec::new(),
        };
        assert_eq!(
            render_exclusions(ExcludeCommand::List, &view(&[], &[])),
            "No directories are being excluded."
        );
        assert_eq!(
            render_exclusions(ExcludeCommand::Add, &view(&["a", "b/c"], &[])),
            "Excluded:\na\nb/c"
        );
        assert_eq!(
            render_exclusions(ExcludeCommand::Remove, &view(&["b/c"], &["a"])),
            "No longer excluded:\na"
        );
        assert_eq!(
            render_exclusions(ExcludeCommand::Remove, &view(&["b/c"], &[])),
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
}
