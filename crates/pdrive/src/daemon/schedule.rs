//! When the daemon works: pure, the time given by the caller as
//! the time elapsed since the daemon started (monotonic), the randomness as a number. The control
//! loop asks [`Schedule::due`] what to do now and [`Schedule::next_wake`] how long it may sleep,
//! and tells it what happened.
//!
//! Two kinds of work: a **run** (`sync_once`: full local scan, remote refresh, plan, actions)
//! and a **poll** (one page of the volume's events, nothing written, to learn whether a run is
//! worth it: at rest the daemon costs Proton one request per poll).
//!
//! Cadence. Polls come every 30 s, give or take 20 %: the official clients' rhythm
//! (`docs/protocol/07-events.md § Cadence`), with a jitter that spreads the polls of several
//! clients over time. After a failure to reach Proton the wait grows as
//! the Fibonacci numbers (× 1, 1, 2, 3, 5, 8, 13…) of a base delay, up to a cap; the first
//! answer ends it. A local change starts a run only once the folder has been quiet for the settle
//! delay, so that a file still being written is not uploaded half-written; a file written
//! without end is held alone after the settle limit, not the others with it. A run also starts
//! on a timer even when nothing is reported, as a safety net against what inotify may lose.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

/// A moment of the daemon's life: the time elapsed since it started, on the monotonic clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Elapsed(pub Duration);

impl Elapsed {
    #[must_use]
    pub fn plus(self, duration: Duration) -> Self {
        Self(self.0.saturating_add(duration))
    }

    #[must_use]
    pub fn since(self, earlier: Self) -> Duration {
        self.0.saturating_sub(earlier.0)
    }
}

/// The daemon's delays. [`Timings::DEFAULT`] in production; shorter in the tests, through
/// `PDRIVE_DAEMON_TIMINGS` (accepted only against a server on the loopback).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timings {
    /// Between two polls of the event stream, ±20 % (Proton asks for at most one poll every 30 s).
    pub poll: Duration,
    /// A file is uploaded only once it has had no event for this long: it is not written any more.
    pub settle: Duration,
    /// A run waits no longer than this after a first local change for the folder to be quiet:
    /// a file written without end does not hold the others back (it is held alone).
    pub settle_limit: Duration,
    /// First wait after a failure to reach Proton, then × 1, 1, 2, 3, 5, 8, 13…, at most
    /// `offline_cap`.
    pub offline_base: Duration,
    pub offline_cap: Duration,
    /// A full run even without any event, as a safety net.
    pub full_rescan: Duration,
    /// The same while some folders have no watch (limit reached, inotify unavailable).
    pub unwatched_rescan: Duration,
    /// Before trying again what needs the user (session, root folder, setup).
    pub attention_retry: Duration,
    /// Before trying again after an error of the database or of the local folder.
    pub error_retry: Duration,
    /// After `SIGTERM`, how long the action in progress may take before the process ends anyway
    /// (its intent stays journaled; the next start resumes from it).
    pub stop_grace: Duration,
    /// Test seam: at most this many inotify watches, as if `max_user_watches` were that low.
    pub max_watches: Option<usize>,
    /// Test seams for the network policy (`NetworkPolicy::request_timeout`, `backoff_base`):
    /// the fake server, stopped, leaves a kept-alive connection unanswered for the whole
    /// timeout.
    pub request_timeout: Option<Duration>,
    pub network_backoff: Option<Duration>,
}

impl Timings {
    pub const DEFAULT: Self = Self {
        poll: Duration::from_secs(30),
        settle: Duration::from_secs(2),
        settle_limit: Duration::from_secs(10),
        offline_base: Duration::from_secs(5),
        offline_cap: Duration::from_mins(5),
        full_rescan: Duration::from_hours(6),
        unwatched_rescan: Duration::from_mins(5),
        attention_retry: Duration::from_mins(1),
        error_retry: Duration::from_mins(1),
        stop_grace: Duration::from_secs(10),
        max_watches: None,
        request_timeout: None,
        network_backoff: None,
    };
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseTimingsError {
    #[error("`{0}` is not `name=value`")]
    NotAPair(String),
    #[error("`{0}` is not a number of milliseconds")]
    NotANumber(String),
    #[error("unknown timing `{0}`")]
    Unknown(String),
}

/// `poll_ms=500,settle_ms=300,max_watches=3`: what differs from [`Timings::DEFAULT`].
pub fn parse_timings(text: &str) -> Result<Timings, ParseTimingsError> {
    text.split(',')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .try_fold(Timings::DEFAULT, |timings, pair| {
            let (name, value) = pair
                .split_once('=')
                .ok_or_else(|| ParseTimingsError::NotAPair(pair.to_owned()))?;
            let number: u64 = value
                .parse()
                .map_err(|_| ParseTimingsError::NotANumber(value.to_owned()))?;
            let millis = Duration::from_millis(number);
            Ok(match name {
                "poll_ms" => Timings {
                    poll: millis,
                    ..timings
                },
                "settle_ms" => Timings {
                    settle: millis,
                    ..timings
                },
                "settle_limit_ms" => Timings {
                    settle_limit: millis,
                    ..timings
                },
                "offline_base_ms" => Timings {
                    offline_base: millis,
                    ..timings
                },
                "offline_cap_ms" => Timings {
                    offline_cap: millis,
                    ..timings
                },
                "full_rescan_ms" => Timings {
                    full_rescan: millis,
                    ..timings
                },
                "unwatched_rescan_ms" => Timings {
                    unwatched_rescan: millis,
                    ..timings
                },
                "attention_retry_ms" => Timings {
                    attention_retry: millis,
                    ..timings
                },
                "error_retry_ms" => Timings {
                    error_retry: millis,
                    ..timings
                },
                "stop_grace_ms" => Timings {
                    stop_grace: millis,
                    ..timings
                },
                "request_timeout_ms" => Timings {
                    request_timeout: Some(millis),
                    ..timings
                },
                "network_backoff_ms" => Timings {
                    network_backoff: Some(millis),
                    ..timings
                },
                "max_watches" => Timings {
                    max_watches: Some(usize::try_from(number).unwrap_or(usize::MAX)),
                    ..timings
                },
                _ => return Err(ParseTimingsError::Unknown(name.to_owned())),
            })
        })
}

/// The wait before the `failures`-th consecutive attempt to reach Proton again: `base` × 1, 1,
/// 2, 3, 5, 8, 13, 21… (Fibonacci, like the SDK), at most `cap`.
#[must_use]
pub fn offline_delay(failures: u32, base: Duration, cap: Duration) -> Duration {
    let (mut previous, mut current) = (0_u32, 1_u32);
    for _ in 1..failures.min(40) {
        (previous, current) = (current, previous.saturating_add(current));
    }
    base.saturating_mul(current).min(cap)
}

/// A suspended machine: the wall clock moved on while the monotonic one stood still (Linux's
/// `CLOCK_MONOTONIC` does not count a suspension). A jump of the wall clock (NTP, by hand) reads
/// the same, and deserves the same: look at both sides again.
#[must_use]
pub fn woke_up(monotonic: Duration, wall: Option<Duration>) -> bool {
    const SLACK: Duration = Duration::from_secs(30);
    match wall {
        Some(wall) => wall > monotonic.saturating_add(SLACK),
        // The wall clock went back.
        None => true,
    }
}

/// What the daemon is to do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    Run,
    Poll,
}

/// How a run ended, for what follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEnd {
    /// It went through (up to date or not): run again at `follow_up` if something is left for
    /// then (a remote change to confirm, a failed action due again).
    Settled { follow_up: Option<Elapsed> },
    /// Proton did not answer.
    Unreachable,
    /// The database or the local folder failed.
    Failed,
}

/// What a poll found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollEnd {
    /// Events, or anything a run must look at.
    Changes,
    Nothing,
    Unreachable,
}

#[derive(Debug, Clone)]
pub struct Schedule {
    timings: Timings,
    /// The first and the last local change not run for yet.
    local: Option<(Elapsed, Elapsed)>,
    /// The last event of each path recently changed: held back from uploads until settled.
    changed_at: HashMap<PathBuf, Elapsed>,
    next_poll: Elapsed,
    /// A run asked for at that moment (a follow-up, events lost, a wake-up).
    run_at: Option<Elapsed>,
    last_run: Elapsed,
    /// Consecutive failures to reach Proton: 0 when online.
    offline: u32,
    watching: Watching,
}

/// Whether inotify sees every local folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watching {
    /// Every folder has a watch.
    Complete,
    /// Some have none (the watch limit, no inotify, the root unwatched): a periodic run is the
    /// only way to see their changes.
    Partial,
}

impl Schedule {
    /// A daemon that just started: a full run at once (changes made while it was stopped have no
    /// event).
    #[must_use]
    pub fn new(timings: Timings, now: Elapsed) -> Self {
        Self {
            timings,
            local: None,
            changed_at: HashMap::new(),
            next_poll: now.plus(timings.poll),
            run_at: Some(now),
            last_run: now,
            offline: 0,
            watching: Watching::Complete,
        }
    }

    #[must_use]
    pub fn timings(&self) -> &Timings {
        &self.timings
    }

    #[must_use]
    pub fn is_offline(&self) -> bool {
        self.offline > 0
    }

    fn poll_interval(&self, jitter_permille: u32) -> Duration {
        // 30 s ± 20 %: `jitter_permille` in 0..=400 maps to 80 %..=120 %.
        self.timings
            .poll
            .saturating_mul(800 + jitter_permille.min(400))
            / 1000
    }

    fn ask_run(&mut self, at: Elapsed) {
        self.run_at = Some(self.run_at.map_or(at, |asked| asked.min(at)));
    }

    /// When the local changes ask for a run: once the folder has been quiet for `settle`, or
    /// `settle_limit` after the first of them.
    fn local_due(&self) -> Option<Elapsed> {
        self.local.map(|(first, last)| {
            last.plus(self.timings.settle)
                .min(first.plus(self.timings.settle_limit))
        })
    }

    fn full_due(&self) -> Elapsed {
        self.last_run.plus(match self.watching {
            Watching::Partial => self.timings.unwatched_rescan,
            Watching::Complete => self.timings.full_rescan,
        })
    }

    /// Local changes at `paths`.
    pub fn local_changes(&mut self, paths: Vec<PathBuf>, now: Elapsed) {
        let first = self.local.map_or(now, |(first, _)| first);
        self.local = Some((first, now));
        for path in paths {
            self.changed_at.insert(path, now);
        }
    }

    /// Events were lost, or the daemon woke up: anything may have changed, on both sides.
    pub fn look_again(&mut self, now: Elapsed) {
        self.ask_run(now);
        if self.offline > 0 {
            self.next_poll = now;
        }
    }

    pub fn set_watching(&mut self, watching: Watching) {
        self.watching = watching;
    }

    /// The paths still being written at `now`: their uploads wait.
    #[must_use]
    pub fn settling(&self, now: Elapsed) -> Vec<PathBuf> {
        self.changed_at
            .iter()
            .filter(|(_, at)| now.since(**at) < self.timings.settle)
            .map(|(path, _)| path.clone())
            .collect()
    }

    #[must_use]
    pub fn due(&self, now: Elapsed) -> Option<Work> {
        // Offline, nothing runs (each run would wait on the network for nothing) but the probe;
        // local changes are kept for when Proton answers again.
        if self.offline > 0 {
            return (now >= self.next_poll).then_some(Work::Poll);
        }
        let run = self.run_at.is_some_and(|at| at <= now)
            || self.local_due().is_some_and(|at| at <= now)
            || self.full_due() <= now;
        if run {
            Some(Work::Run)
        } else {
            (now >= self.next_poll).then_some(Work::Poll)
        }
    }

    /// The next moment something is due.
    #[must_use]
    pub fn next_wake(&self) -> Elapsed {
        if self.offline > 0 {
            return self.next_poll;
        }
        [
            Some(self.next_poll),
            self.run_at,
            self.local_due(),
            Some(self.full_due()),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(self.next_poll)
    }

    /// A run starts now: it sees every local change made so far, and reads the event stream.
    pub fn run_started(&mut self, now: Elapsed) {
        self.local = None;
        self.run_at = None;
        self.last_run = now;
    }

    pub fn run_ended(&mut self, end: RunEnd, now: Elapsed, jitter_permille: u32) {
        let settle = self.timings.settle;
        // Held back as still being written when the run started: run again once they are
        // quiet — at once if they became so during a run that took longer than their settling
        // (a loaded machine), or nothing would ever send them.
        let settled_at = self
            .changed_at
            .values()
            .map(|at| at.plus(settle))
            .filter(|at| *at > self.last_run)
            .min()
            .map(|at| at.max(now));
        self.changed_at.retain(|_, at| now.since(*at) < settle);
        match end {
            RunEnd::Settled { follow_up } => {
                self.offline = 0;
                self.next_poll = now.plus(self.poll_interval(jitter_permille));
                for at in [settled_at, follow_up].into_iter().flatten() {
                    self.ask_run(at);
                }
            }
            RunEnd::Unreachable => {
                self.offline = self.offline.saturating_add(1);
                self.next_poll = now.plus(offline_delay(
                    self.offline,
                    self.timings.offline_base,
                    self.timings.offline_cap,
                ));
            }
            RunEnd::Failed => {
                self.ask_run(now.plus(self.timings.error_retry));
                self.next_poll = now.plus(self.poll_interval(jitter_permille));
            }
        }
    }

    pub fn poll_ended(&mut self, end: PollEnd, now: Elapsed, jitter_permille: u32) {
        match end {
            PollEnd::Changes => {
                self.offline = 0;
                self.ask_run(now);
                self.next_poll = now.plus(self.poll_interval(jitter_permille));
            }
            PollEnd::Nothing => {
                // Back from offline: what was held meanwhile (local changes) runs now.
                if self.offline > 0 {
                    self.ask_run(now);
                }
                self.offline = 0;
                self.next_poll = now.plus(self.poll_interval(jitter_permille));
            }
            PollEnd::Unreachable => {
                self.offline = self.offline.saturating_add(1);
                self.next_poll = now.plus(offline_delay(
                    self.offline,
                    self.timings.offline_base,
                    self.timings.offline_cap,
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> Elapsed {
        Elapsed(Duration::from_secs(seconds))
    }

    fn quiet(now: Elapsed) -> Schedule {
        let mut schedule = Schedule::new(Timings::DEFAULT, now);
        schedule.run_started(now);
        schedule.run_ended(RunEnd::Settled { follow_up: None }, now, 200);
        schedule
    }

    #[test]
    fn a_new_daemon_runs_at_once() {
        let schedule = Schedule::new(Timings::DEFAULT, at(0));
        assert_eq!(schedule.due(at(0)), Some(Work::Run));
    }

    #[test]
    fn at_rest_only_the_stream_is_polled_every_30_seconds_give_or_take_20_percent() {
        let mut schedule = quiet(at(0));
        assert_eq!(schedule.due(at(29)), None);
        assert_eq!(schedule.next_wake(), at(30));
        assert_eq!(schedule.due(at(30)), Some(Work::Poll));
        schedule.poll_ended(PollEnd::Nothing, at(30), 0);
        assert_eq!(schedule.next_wake(), at(54));
        schedule.poll_ended(PollEnd::Nothing, at(54), 400);
        assert_eq!(schedule.next_wake(), at(90));
        schedule.poll_ended(PollEnd::Changes, at(90), 200);
        assert_eq!(schedule.due(at(90)), Some(Work::Run));
    }

    #[test]
    fn local_changes_run_once_the_folder_is_quiet_or_after_the_limit() {
        let mut schedule = quiet(at(0));
        schedule.local_changes(vec![PathBuf::from("a")], at(1));
        assert_eq!(schedule.due(at(2)), None);
        schedule.local_changes(vec![PathBuf::from("a")], at(2));
        assert_eq!(schedule.next_wake(), at(4));
        assert_eq!(schedule.due(at(4)), Some(Work::Run));
        // A file written without end: the run comes 10 s after the first change anyway.
        let mut schedule = quiet(at(0));
        for second in 1..=10 {
            schedule.local_changes(vec![PathBuf::from("log")], at(second));
        }
        assert_eq!(schedule.due(at(10)), None);
        assert_eq!(schedule.due(at(11)), Some(Work::Run));
        assert_eq!(schedule.settling(at(11)), vec![PathBuf::from("log")]);
    }

    #[test]
    fn a_file_held_back_as_settling_is_run_for_again_once_quiet() {
        let mut schedule = quiet(at(0));
        schedule.local_changes(vec![PathBuf::from("a")], at(10));
        schedule.local_changes(vec![PathBuf::from("b")], at(11));
        schedule.run_started(at(11));
        assert_eq!(schedule.settling(at(11)).len(), 2);
        schedule.run_ended(RunEnd::Settled { follow_up: None }, at(11), 200);
        assert_eq!(schedule.next_wake(), at(12));
        assert_eq!(schedule.settling(at(12)), vec![PathBuf::from("b")]);
        assert_eq!(schedule.due(at(12)), Some(Work::Run));
        schedule.run_started(at(13));
        schedule.run_ended(RunEnd::Settled { follow_up: None }, at(13), 200);
        assert!(schedule.settling(at(13)).is_empty());
        assert_eq!(schedule.due(at(14)), None);
    }

    /// Found by the daemon's integration tests on a loaded machine: a file held back at the
    /// start of a run that outlasted its settling was never run for again (the run seemed to see
    /// it settled).
    #[test]
    fn a_file_held_back_by_a_run_longer_than_its_settling_is_run_for_at_its_end() {
        let mut schedule = quiet(at(0));
        schedule.local_changes(vec![PathBuf::from("a")], at(10));
        schedule.run_started(at(10));
        assert_eq!(schedule.settling(at(10)), vec![PathBuf::from("a")]);
        schedule.run_ended(RunEnd::Settled { follow_up: None }, at(15), 200);
        assert_eq!(schedule.due(at(15)), Some(Work::Run));
        schedule.run_started(at(15));
        assert!(schedule.settling(at(15)).is_empty());
        schedule.run_ended(RunEnd::Settled { follow_up: None }, at(16), 200);
        assert_eq!(schedule.due(at(17)), None);
    }

    #[test]
    fn offline_probes_back_off_like_the_sdk_and_hold_local_runs() {
        let timings = Timings::DEFAULT;
        let delays: Vec<u64> = (1..=10)
            .map(|failures| {
                offline_delay(failures, timings.offline_base, timings.offline_cap).as_secs()
            })
            .collect();
        assert_eq!(delays, [5, 5, 10, 15, 25, 40, 65, 105, 170, 275]);
        assert_eq!(
            offline_delay(u32::MAX, timings.offline_base, timings.offline_cap),
            Duration::from_mins(5)
        );
        let mut schedule = quiet(at(0));
        schedule.run_started(at(1));
        schedule.run_ended(RunEnd::Unreachable, at(1), 200);
        assert!(schedule.is_offline());
        schedule.local_changes(vec![PathBuf::from("a")], at(2));
        assert_eq!(schedule.due(at(5)), None);
        assert_eq!(schedule.next_wake(), at(6));
        assert_eq!(schedule.due(at(6)), Some(Work::Poll));
        schedule.poll_ended(PollEnd::Unreachable, at(6), 200);
        assert_eq!(schedule.next_wake(), at(11));
        schedule.poll_ended(PollEnd::Unreachable, at(11), 200);
        assert_eq!(schedule.next_wake(), at(21));
        // Back: what waited runs at once.
        schedule.poll_ended(PollEnd::Nothing, at(21), 200);
        assert!(!schedule.is_offline());
        assert_eq!(schedule.due(at(21)), Some(Work::Run));
    }

    #[test]
    fn waking_up_looks_again_at_once_even_offline() {
        let mut schedule = quiet(at(0));
        schedule.poll_ended(PollEnd::Unreachable, at(30), 200);
        schedule.look_again(at(31));
        assert_eq!(schedule.due(at(31)), Some(Work::Poll));
        schedule.poll_ended(PollEnd::Nothing, at(31), 200);
        assert_eq!(schedule.due(at(31)), Some(Work::Run));
    }

    #[test]
    fn follow_ups_full_rescans_and_errors_ask_for_runs() {
        let mut schedule = quiet(at(0));
        schedule.run_started(at(1));
        schedule.run_ended(
            RunEnd::Settled {
                follow_up: Some(at(4)),
            },
            at(1),
            200,
        );
        assert_eq!(schedule.next_wake(), at(4));
        let mut schedule = quiet(at(0));
        assert_eq!(schedule.due(at(6 * 3600)), Some(Work::Run));
        schedule.set_watching(Watching::Partial);
        assert_eq!(schedule.due(at(300)), Some(Work::Run));
        schedule.run_started(at(300));
        schedule.run_ended(RunEnd::Failed, at(300), 200);
        assert_eq!(schedule.due(at(330)), Some(Work::Poll));
        schedule.poll_ended(PollEnd::Nothing, at(330), 200);
        assert_eq!(schedule.due(at(360)), Some(Work::Run));
    }

    #[test]
    fn a_suspension_shows_as_the_wall_clock_running_ahead() {
        let minute = Duration::from_mins(1);
        assert!(!woke_up(minute, Some(minute)));
        assert!(!woke_up(minute, Some(minute + Duration::from_secs(5))));
        assert!(woke_up(minute, Some(Duration::from_hours(8))));
        assert!(woke_up(minute, None));
    }

    #[test]
    fn timings_are_read_from_the_test_override() {
        let timings = parse_timings("poll_ms=500, settle_ms=300,max_watches=3").unwrap();
        assert_eq!(timings.poll, Duration::from_millis(500));
        assert_eq!(timings.settle, Duration::from_millis(300));
        assert_eq!(timings.max_watches, Some(3));
        assert_eq!(timings.full_rescan, Timings::DEFAULT.full_rescan);
        assert_eq!(
            parse_timings("poll=5"),
            Err(ParseTimingsError::Unknown("poll".to_owned()))
        );
        assert_eq!(
            parse_timings("poll_ms"),
            Err(ParseTimingsError::NotAPair("poll_ms".to_owned()))
        );
        assert_eq!(
            parse_timings("poll_ms=soon"),
            Err(ParseTimingsError::NotANumber("soon".to_owned()))
        );
        assert_eq!(parse_timings(""), Ok(Timings::DEFAULT));
    }
}
