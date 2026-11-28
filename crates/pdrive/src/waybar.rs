//! `pdrive waybar` (ARCHITECTURE § 12, ticket 021): the status for a waybar `custom` module with
//! `"return-type": "json"`, one JSON object per line, a new line only when what it shows changes.
//!
//! No polling: the module subscribes to the daemon (`subscribe`) and blocks until the daemon
//! writes. While no daemon runs, it shows `stopped` and tries again every 5 s. Standard output
//! carries these lines and nothing else (waybar reads every line as an update).
//!
//! Waybar can go away without killing the module (a crash, a reload that leaves the child
//! behind): the module watches its standard output along with the socket, and ends as soon as
//! the pipe's reader is gone, rather than lingering until the next change.

use std::io::Write;
use std::os::fd::BorrowedFd;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;

use crate::cli::render_status;
use crate::ipc::{self, Client, ConnectError, Reply, Request, StatusState, StatusView};
use crate::{Environment, Exit, RunError};

/// Between two attempts to reach a daemon that does not answer.
const RETRY: Duration = Duration::from_secs(5);

/// What the module shows.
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

/// The icon waybar picks from `format-icons` (`alt`). Fewer than the daemon's states: what needs
/// the user shares one icon, and so does whatever is working; the class tells them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Icon {
    UpToDate,
    Syncing,
    Paused,
    Offline,
    Attention,
    Error,
    Stopped,
}

impl Icon {
    fn name(self) -> &'static str {
        match self {
            Self::UpToDate => "up_to_date",
            Self::Syncing => "syncing",
            Self::Paused => "paused",
            Self::Offline => "offline",
            Self::Attention => "attention",
            Self::Error => "error",
            Self::Stopped => "stopped",
        }
    }
}

/// Waybar reads `text` and `tooltip` as Pango markup: a file name with `&` or `<` in a problem
/// would otherwise break the whole label.
fn markup(text: &str) -> String {
    text.chars().fold(
        String::with_capacity(text.len()),
        |mut escaped, character| {
            match character {
                '&' => escaped.push_str("&amp;"),
                '<' => escaped.push_str("&lt;"),
                '>' => escaped.push_str("&gt;"),
                '"' => escaped.push_str("&quot;"),
                '\'' => escaped.push_str("&#39;"),
                other => escaped.push(other),
            }
            escaped
        },
    )
}

fn counted(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

/// The line for `shown`, without its `\n`: `{"text":…,"alt":…,"tooltip":…,"class":[…]}`. The
/// text is short (a bar has little room; the reasons are in the tooltip, which is what
/// `pdrive status` prints); the classes are the icon's, then the daemon's precise state when it
/// is finer (`attention` and `waiting`), for the style sheet.
#[must_use]
pub fn line(shown: &Shown) -> String {
    let (text, icon, precise, tooltip) = match shown {
        Shown::Stopped => (
            "Not running".to_owned(),
            Icon::Stopped,
            None,
            "pdrive isn't running! Start it with `pdrive start`.".to_owned(),
        ),
        Shown::Unreachable(reason) => (
            "Error".to_owned(),
            Icon::Error,
            Some("unreachable"),
            format!("pdrive: {reason}"),
        ),
        Shown::Daemon(view) => {
            let (text, icon, precise) = match view.state {
                StatusState::UpToDate => (view.text.clone(), Icon::UpToDate, None),
                StatusState::Starting => (view.text.clone(), Icon::Syncing, Some("starting")),
                StatusState::Syncing => (view.text.clone(), Icon::Syncing, None),
                StatusState::Paused => (view.text.clone(), Icon::Paused, None),
                StatusState::Offline => (view.text.clone(), Icon::Offline, None),
                StatusState::Waiting => (
                    format!(
                        "Waiting: {}",
                        counted(view.held_deletions, "deletion", "deletions")
                    ),
                    Icon::Attention,
                    Some("waiting"),
                ),
                StatusState::Incomplete => (view.text.clone(), Icon::Attention, Some("incomplete")),
                StatusState::Attention => ("Needs attention".to_owned(), Icon::Attention, None),
                StatusState::Error => ("Error".to_owned(), Icon::Error, None),
                // The daemon never says so of itself; shown as if no daemon answered.
                StatusState::NotRunning => ("Not running".to_owned(), Icon::Stopped, None),
            };
            (text, icon, precise, render_status(view))
        }
    };
    let class: Vec<&str> = std::iter::once(icon.name()).chain(precise).collect();
    // A `Value` of strings: its `Display` is the JSON text, on one line (a `\n` in a string is
    // escaped), and cannot fail.
    serde_json::json!({
        "text": markup(&text),
        "alt": icon.name(),
        "tooltip": markup(&tooltip),
        "class": class,
    })
    .to_string()
}

/// What a wait ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waited {
    /// Waybar is gone: nobody reads the module's lines any more.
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
        // `poll` itself failed (out of memory): the module cannot watch, it still works.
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

/// Runs until waybar goes away. `stdout` is where the lines go; `watched` is the process's own
/// standard output, which the binary passes as `stdout` too, watched for its reader leaving.
pub fn run(
    environment: &Environment,
    stdout: &mut impl Write,
    watched: BorrowedFd<'_>,
) -> Result<Exit, RunError> {
    let mut last: Option<String> = None;
    let mut show = |shown: &Shown| -> Result<(), RunError> {
        let next = line(shown);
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
            reason: None,
            syncing: 0,
            held_deletions: 0,
            problems: Vec::new(),
        }
    }

    /// The line, checked to be one JSON object of exactly waybar's four fields, on one line.
    fn parsed(shown: &Shown) -> Value {
        let line = line(shown);
        assert!(!line.contains('\n') && !line.contains('\r'), "{line}");
        let value: Value = serde_json::from_str(&line).unwrap();
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["alt", "class", "text", "tooltip"], "{line}");
        value
    }

    #[test]
    fn every_state_has_its_text_icon_and_classes() {
        let waiting = StatusView {
            held_deletions: 12,
            ..view(
                StatusState::Waiting,
                "Waiting: 12 deletions need confirmation (pdrive resume --allow-deletions)",
            )
        };
        let one_waiting = StatusView {
            held_deletions: 1,
            ..view(
                StatusState::Waiting,
                "Waiting: 1 deletion needs confirmation (pdrive resume --allow-deletions)",
            )
        };
        let offline = StatusView {
            reason: Some("connection refused".to_owned()),
            ..view(StatusState::Offline, "Offline")
        };
        let attention = StatusView {
            reason: Some("signed out".to_owned()),
            ..view(StatusState::Attention, "Needs attention: signed out")
        };
        let error = StatusView {
            reason: Some("disk full".to_owned()),
            ..view(StatusState::Error, "Error: disk full")
        };
        let cases = [
            (
                Shown::Daemon(view(StatusState::UpToDate, "Up to date")),
                "Up to date",
                "up_to_date",
                vec!["up_to_date"],
                "Up to date",
            ),
            (
                Shown::Daemon(view(StatusState::Starting, "Starting...")),
                "Starting...",
                "syncing",
                vec!["syncing", "starting"],
                "Starting...",
            ),
            (
                Shown::Daemon(view(StatusState::Syncing, "Syncing 3 files")),
                "Syncing 3 files",
                "syncing",
                vec!["syncing"],
                "Syncing 3 files",
            ),
            (
                Shown::Daemon(view(StatusState::Paused, "Paused")),
                "Paused",
                "paused",
                vec!["paused"],
                "Paused",
            ),
            (
                Shown::Daemon(offline),
                "Offline",
                "offline",
                vec!["offline"],
                "Offline\n  connection refused",
            ),
            (
                Shown::Daemon(waiting),
                "Waiting: 12 deletions",
                "attention",
                vec!["attention", "waiting"],
                "Waiting: 12 deletions need confirmation (pdrive resume --allow-deletions)",
            ),
            (
                Shown::Daemon(one_waiting),
                "Waiting: 1 deletion",
                "attention",
                vec!["attention", "waiting"],
                "Waiting: 1 deletion needs confirmation (pdrive resume --allow-deletions)",
            ),
            (
                Shown::Daemon(view(StatusState::Incomplete, "Synced, except 2 problems")),
                "Synced, except 2 problems",
                "attention",
                vec!["attention", "incomplete"],
                "Synced, except 2 problems",
            ),
            (
                Shown::Daemon(attention),
                "Needs attention",
                "attention",
                vec!["attention"],
                "Needs attention: signed out",
            ),
            (
                Shown::Daemon(error),
                "Error",
                "error",
                vec!["error"],
                "Error: disk full",
            ),
            (
                Shown::Daemon(view(StatusState::NotRunning, "Not running")),
                "Not running",
                "stopped",
                vec!["stopped"],
                "Not running",
            ),
            (
                Shown::Stopped,
                "Not running",
                "stopped",
                vec!["stopped"],
                "pdrive isn&#39;t running! Start it with `pdrive start`.",
            ),
            (
                Shown::Unreachable("XDG_RUNTIME_DIR is not set".to_owned()),
                "Error",
                "error",
                vec!["error", "unreachable"],
                "pdrive: XDG_RUNTIME_DIR is not set",
            ),
        ];
        for (shown, text, alt, class, tooltip) in cases {
            let value = parsed(&shown);
            assert_eq!(value["text"], text, "{shown:?}");
            assert_eq!(value["alt"], alt, "{shown:?}");
            assert_eq!(value["class"], serde_json::json!(class), "{shown:?}");
            assert_eq!(value["tooltip"], tooltip, "{shown:?}");
        }
    }

    #[test]
    fn the_problems_are_in_the_tooltip_escaped_for_pango_on_one_line() {
        let problems: Vec<ProblemView> = (0..12)
            .map(|index| ProblemView {
                path: Some(format!("R&D <{index}>.txt")),
                problem: format!("R&D <{index}>.txt: unsyncable (\"why\")"),
            })
            .collect();
        let shown = Shown::Daemon(StatusView {
            problems,
            ..view(StatusState::Incomplete, "Synced, except 12 problems")
        });
        let line = line(&shown);
        assert!(!line.contains("R&D"), "{line}");
        assert!(!line.contains('<'), "{line}");
        let value = parsed(&shown);
        let tooltip = value["tooltip"].as_str().unwrap();
        let lines: Vec<&str> = tooltip.lines().collect();
        // The headline, ten problems, then how many more.
        assert_eq!(lines.len(), 12, "{tooltip}");
        assert_eq!(lines[0], "Synced, except 12 problems");
        assert_eq!(
            lines[1],
            "  R&amp;D &lt;0&gt;.txt: unsyncable (&quot;why&quot;)"
        );
        assert_eq!(
            lines[11],
            "  … and 2 more (pdrive status --json lists them all)"
        );
        // A reason with markup in it does not leak into the label either.
        let value = parsed(&Shown::Daemon(StatusView {
            reason: Some("<b>bold</b> & co".to_owned()),
            ..view(StatusState::Offline, "Offline")
        }));
        assert_eq!(
            value["tooltip"],
            "Offline\n  &lt;b&gt;bold&lt;/b&gt; &amp; co"
        );
    }

    #[test]
    fn the_packaged_waybar_settings_match_the_module() {
        // A block to paste into waybar's settings: its comments are whole lines.
        let packaged = include_str!("../../../packaging/waybar-module.jsonc");
        let block: String = packaged
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let settings: Value = serde_json::from_str(&format!("{{{block}}}")).unwrap();
        let module = &settings["custom/pdrive"];
        assert!(
            module["exec"].as_str().unwrap().ends_with("pdrive waybar"),
            "{module}"
        );
        assert_eq!(module["return-type"], "json");
        // The module loops itself: an interval would make waybar run it again and again.
        assert!(module.get("interval").is_none(), "{module}");
        assert!(module["restart-interval"].as_u64().unwrap() > 0);
        let mut icons: Vec<&str> = module["format-icons"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        icons.sort_unstable();
        let mut alts: Vec<&str> = [
            Icon::UpToDate,
            Icon::Syncing,
            Icon::Paused,
            Icon::Offline,
            Icon::Attention,
            Icon::Error,
            Icon::Stopped,
        ]
        .into_iter()
        .map(Icon::name)
        .collect();
        alts.sort_unstable();
        assert_eq!(icons, alts);
    }

    #[test]
    fn only_a_change_of_what_is_shown_changes_the_line() {
        let syncing = |count: usize| {
            Shown::Daemon(StatusView {
                syncing: count,
                ..view(StatusState::Syncing, &format!("Syncing {count} files"))
            })
        };
        assert_eq!(line(&syncing(3)), line(&syncing(3)));
        assert_ne!(line(&syncing(3)), line(&syncing(4)));
        assert_ne!(line(&Shown::Stopped), line(&syncing(3)));
    }
}
