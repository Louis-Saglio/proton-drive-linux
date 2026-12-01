//! `pdrive status --follow` (ARCHITECTURE § 12, tickets 021 and 023a): the status now, then again
//! at each change of what it shows, until whoever reads it goes away. With `--json`, one line in
//! the format of `pdrive status --json` each time: what the Omarchy bar's widget reads
//! (`packaging/omarchy-plugin/`).
//!
//! No polling: it subscribes to the daemon (`subscribe`) and blocks until the daemon writes.
//! While no daemon runs, it shows `Not running` and tries again every 5 s. Standard output
//! carries the statuses and nothing else (a bar reads every line as one).
//!
//! The bar can go away without killing it (a crash, a reload that leaves the child behind): it
//! watches its standard output along with the socket, and ends as soon as the pipe's reader is
//! gone, rather than lingering until the next change.

use std::io::Write;
use std::os::fd::BorrowedFd;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;

use crate::cli::{Rendering, json_line, render_status};
use crate::ipc::{self, Client, ConnectError, Reply, Request, StatusState, StatusView};
use crate::{Environment, Exit, RunError};

/// Between two attempts to reach a daemon that does not answer.
const RETRY: Duration = Duration::from_secs(5);

/// What is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    /// What the daemon said.
    Daemon(StatusView),
    /// No daemon listens.
    Stopped,
    /// The daemon cannot be reached, for a reason other than not running (no
    /// `XDG_RUNTIME_DIR`, a socket that refuses): the reason, as the user reads it.
    Unreachable(String),
}

/// The status shown, as `pdrive status` prints it (`--json`: one line), without its last `\n`.
/// No daemon is `pdrive status`'s own `Not running`; a daemon out of reach is an `error`, its
/// reason the reason.
#[must_use]
pub fn render(shown: &Shown, rendering: Rendering) -> String {
    let view = match shown {
        Shown::Daemon(view) => view.clone(),
        Shown::Stopped => StatusView::not_running(),
        Shown::Unreachable(reason) => StatusView {
            state: StatusState::Error,
            text: format!("Error: {reason}"),
            reason: Some(reason.clone()),
            ..StatusView::not_running()
        },
    };
    match rendering {
        Rendering::Json => json_line(&view),
        Rendering::Text => render_status(&view),
    }
}

/// What a wait ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waited {
    /// Nobody reads the lines any more.
    ReaderGone,
    /// The daemon wrote (or hung up).
    Socket,
    /// The time was up, or a signal interrupted the wait.
    Nothing,
}

/// Waits for the daemon's socket to be readable (if any), for the reader of standard output to
/// go away, or for `timeout` (none: forever). Standard output is polled for no event: the
/// kernel reports an error or a hang-up on it regardless (`POLLERR` on a pipe whose reader
/// closed, `POLLHUP` on a terminal hung up), and nothing for a file or `/dev/null`.
fn wait(watched: BorrowedFd<'_>, socket: Option<&Client>, timeout: Option<Duration>) -> Waited {
    let timespec = timeout.map(|timeout| Timespec {
        tv_sec: i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(timeout.subsec_nanos()),
    });
    let mut descriptors: Vec<PollFd<'_>> =
        std::iter::once(PollFd::new(&watched, PollFlags::empty()))
            .chain(socket.map(|client| PollFd::new(client, PollFlags::IN | PollFlags::RDHUP)))
            .collect();
    match poll(&mut descriptors, timespec.as_ref()) {
        Ok(0) | Err(Errno::INTR) => Waited::Nothing,
        Ok(_) => {
            let mut events = descriptors.iter().map(PollFd::revents);
            let output = events.next().unwrap_or_else(PollFlags::empty);
            if output.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
                Waited::ReaderGone
            } else if events.next().is_some_and(|socket| !socket.is_empty()) {
                Waited::Socket
            } else {
                Waited::Nothing
            }
        }
        // `poll` itself failed (out of memory): it cannot watch, it still works.
        Err(_) => {
            if socket.is_some() {
                Waited::Socket
            } else {
                std::thread::sleep(timeout.unwrap_or(RETRY));
                Waited::Nothing
            }
        }
    }
}

/// Runs until the reader goes away. `stdout` is where the statuses go; `watched` is the
/// process's own standard output, which the binary passes as `stdout` too, watched for its
/// reader leaving.
pub fn run(
    rendering: Rendering,
    environment: &Environment,
    stdout: &mut impl Write,
    watched: BorrowedFd<'_>,
) -> Result<Exit, RunError> {
    let mut last: Option<String> = None;
    let mut show = |shown: &Shown| -> Result<(), RunError> {
        let next = render(shown, rendering);
        if last.as_ref() != Some(&next) {
            writeln!(stdout, "{next}")
                .and_then(|()| stdout.flush())
                .map_err(RunError::Output)?;
            last = Some(next);
        }
        Ok(())
    };
    loop {
        let shown = match ipc::socket_path(environment.runtime_dir.as_deref()) {
            Err(error) => Shown::Unreachable(error.to_string()),
            Ok(socket) => match Client::connect(&socket) {
                Err(ConnectError::NotRunning) => Shown::Stopped,
                Err(error) => Shown::Unreachable(error.to_string()),
                Ok(mut client) => {
                    if client.send(&Request::Subscribe).is_ok() {
                        loop {
                            if !client.has_buffered() {
                                match wait(watched, Some(&client), None) {
                                    Waited::ReaderGone => return Ok(Exit::Success),
                                    Waited::Nothing => continue,
                                    Waited::Socket => {}
                                }
                            }
                            match client.receive() {
                                Ok(Reply::Status(view)) => show(&Shown::Daemon(view))?,
                                // Hung up (stopped, or restarting), or not a status: the daemon
                                // is asked again after the pause, as if it had stopped.
                                Ok(_) | Err(_) => break,
                            }
                        }
                    }
                    Shown::Stopped
                }
            },
        };
        show(&shown)?;
        if wait(watched, None, Some(RETRY)) == Waited::ReaderGone {
            return Ok(Exit::Success);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::ProblemView;
    use serde_json::Value;

    fn view(state: StatusState, text: &str) -> StatusView {
        StatusView {
            state,
            text: text.to_owned(),
            ..StatusView::not_running()
        }
    }

    /// The JSON line, checked to be one object on one line that reads back as the status.
    fn parsed(shown: &Shown) -> (StatusView, Value) {
        let line = render(shown, Rendering::Json);
        assert!(!line.contains('\n') && !line.contains('\r'), "{line}");
        (
            serde_json::from_str(&line).unwrap(),
            serde_json::from_str(&line).unwrap(),
        )
    }

    #[test]
    fn every_state_is_one_json_line_of_the_status() {
        for state in StatusState::ALL {
            let shown = Shown::Daemon(StatusView {
                reason: Some("why".to_owned()),
                syncing: 2,
                held_deletions: 1,
                local_root: Some("/home/alice/ProtonDrive".to_owned()),
                in_progress: vec!["a.txt".to_owned()],
                ..view(state, "The headline")
            });
            let (back, value) = parsed(&shown);
            assert_eq!(Shown::Daemon(back), shown);
            let mut keys: Vec<&str> = value
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            keys.sort_unstable();
            assert_eq!(
                keys,
                [
                    "held_deletions",
                    "in_progress",
                    "local_root",
                    "problems",
                    "reason",
                    "state",
                    "syncing",
                    "text"
                ]
            );
        }
    }

    #[test]
    fn no_daemon_and_a_daemon_out_of_reach_are_statuses_too() {
        let (stopped, value) = parsed(&Shown::Stopped);
        assert_eq!(stopped, StatusView::not_running());
        assert_eq!(value["state"], "not_running");
        assert_eq!(value["local_root"], Value::Null);
        assert_eq!(render(&Shown::Stopped, Rendering::Text), "Not running");

        let unreachable = Shown::Unreachable("XDG_RUNTIME_DIR is not set".to_owned());
        let (view, _) = parsed(&unreachable);
        assert_eq!(view.state, StatusState::Error);
        assert_eq!(view.text, "Error: XDG_RUNTIME_DIR is not set");
        assert_eq!(view.reason.as_deref(), Some("XDG_RUNTIME_DIR is not set"));
        assert_eq!(
            render(&unreachable, Rendering::Text),
            "Error: XDG_RUNTIME_DIR is not set"
        );
    }

    #[test]
    fn texts_from_the_daemon_are_carried_as_they_are_on_one_line() {
        // Not escaped for any markup: the widget shows them as plain text. Only JSON's own
        // escapes, so that a line break in a name never breaks the line.
        let problems: Vec<ProblemView> = (0..12)
            .map(|index| ProblemView {
                path: Some(format!("R&D <{index}>\n.txt")),
                problem: format!("R&D <{index}>\n.txt: unsyncable (\"why\")"),
            })
            .collect();
        let shown = Shown::Daemon(StatusView {
            problems,
            in_progress: vec!["<b>bold</b> & co\u{202e}.txt".to_owned()],
            ..view(StatusState::Incomplete, "Synced, except 12 problems")
        });
        let (back, _) = parsed(&shown);
        assert_eq!(back.problems.len(), 12);
        assert_eq!(
            back.problems[3].problem,
            "R&D <3>\n.txt: unsyncable (\"why\")"
        );
        assert_eq!(back.in_progress, ["<b>bold</b> & co\u{202e}.txt"]);
        // The text form is `pdrive status`'s: ten problems, then how many more.
        let text = render(&shown, Rendering::Text);
        assert!(
            text.starts_with("Synced, except 12 problems\n  R&D <0>"),
            "{text}"
        );
        assert!(
            text.ends_with("  … and 2 more (pdrive status --json lists them all)"),
            "{text}"
        );
    }

    #[test]
    fn only_a_change_of_what_is_shown_changes_the_line() {
        let syncing = |count: usize| {
            Shown::Daemon(StatusView {
                syncing: count,
                ..view(StatusState::Syncing, &format!("Syncing {count} files"))
            })
        };
        for rendering in [Rendering::Json, Rendering::Text] {
            assert_eq!(
                render(&syncing(3), rendering),
                render(&syncing(3), rendering)
            );
            assert_ne!(
                render(&syncing(3), rendering),
                render(&syncing(4), rendering)
            );
            assert_ne!(
                render(&Shown::Stopped, rendering),
                render(&syncing(3), rendering)
            );
        }
    }
}
