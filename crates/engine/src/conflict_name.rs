//! Names of conflict copies (`DEVELOPER_GUIDE` § Conflicts and conflicted-copy names): pdrive's own
//! format, with the device to tell two machines apart (the community client's bug B251) and the
//! time to tell two conflicts of the same day apart:
//! `rapport (conflicted copy laptop 2026-11-28 143005).pdf`.
//!
//! The extension of a file is kept (so the copy opens with the same application), the name is
//! cut at a character boundary to stay within 255 bytes, and a name already taken gets a number:
//! `rapport (conflicted copy laptop 2026-11-28 143005 2).pdf`.

use std::collections::HashSet;
use std::fmt;
use std::hash::BuildHasher;

use crate::model::{MAX_NAME_BYTES, NodeKind, NodeName};

/// Longest device name kept in a conflict copy's name; with the longest extension kept, the
/// original name keeps at least 69 bytes.
pub const MAX_DEVICE_NAME_BYTES: usize = 64;

/// Longest extension kept apart from the stem (dot included); a longer "extension" is just part
/// of the name.
const MAX_EXTENSION_BYTES: usize = 64;

/// The machine's name as it appears in conflict copies (the host name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceName(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidDeviceName {
    Empty,
    TooLong,
    /// `/`, NUL or a control character: it would end up in a file name.
    ForbiddenCharacter,
}

impl fmt::Display for InvalidDeviceName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Empty => "the device name is empty",
            Self::TooLong => "the device name is longer than 64 bytes",
            Self::ForbiddenCharacter => "the device name contains `/` or a control character",
        })
    }
}

impl std::error::Error for InvalidDeviceName {}

impl DeviceName {
    pub fn new(name: String) -> Result<Self, InvalidDeviceName> {
        if name.is_empty() {
            Err(InvalidDeviceName::Empty)
        } else if name.len() > MAX_DEVICE_NAME_BYTES {
            Err(InvalidDeviceName::TooLong)
        } else if name
            .chars()
            .any(|character| character == '/' || character.is_control())
        {
            Err(InvalidDeviceName::ForbiddenCharacter)
        } else {
            Ok(Self(name))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A civil date and time (the machine's local time, as the user reads it), to the second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConflictTime {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidConflictTime;

impl fmt::Display for InvalidConflictTime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("not a valid date and time between the years 1 and 9999")
    }
}

impl std::error::Error for InvalidConflictTime {}

impl ConflictTime {
    pub fn new(
        year: u16,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
    ) -> Result<Self, InvalidConflictTime> {
        let leap =
            (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
        let days_in_month = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return Err(InvalidConflictTime),
        };
        if (1..=9999).contains(&year)
            && (1..=days_in_month).contains(&day)
            && hour < 24
            && minute < 60
            && second < 60
        {
            Ok(Self {
                year,
                month,
                day,
                hour,
                minute,
                second,
            })
        } else {
            Err(InvalidConflictTime)
        }
    }

    // The same civil time dates the entries of the XDG trash (`DeletionDate`, local time too).

    #[must_use]
    pub fn year(self) -> u16 {
        self.year
    }

    #[must_use]
    pub fn month(self) -> u8 {
        self.month
    }

    #[must_use]
    pub fn day(self) -> u8 {
        self.day
    }

    #[must_use]
    pub fn hour(self) -> u8 {
        self.hour
    }

    #[must_use]
    pub fn minute(self) -> u8 {
        self.minute
    }

    #[must_use]
    pub fn second(self) -> u8 {
        self.second
    }
}

/// Who and when, for every conflict copy of one reconciliation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictLabel {
    pub device: DeviceName,
    pub time: ConflictTime,
}

/// Splits a file name into stem and extension: the extension starts at the last dot, unless the
/// dot opens the name (`.bashrc` has none) or ends it (`notes.` has none).
fn split_extension(name: &str, kind: NodeKind) -> (&str, &str) {
    if kind == NodeKind::Folder {
        return (name, "");
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() && name.len() - dot <= MAX_EXTENSION_BYTES => {
            name.split_at(dot)
        }
        _ => (name, ""),
    }
}

/// The longest prefix of `text` of at most `budget` bytes ending on a character boundary.
fn truncate_at_char_boundary(text: &str, budget: usize) -> &str {
    if text.len() <= budget {
        return text;
    }
    let end = (0..=budget)
        .rev()
        .find(|&index| text.is_char_boundary(index))
        .unwrap_or(0);
    text.get(..end).unwrap_or("")
}

/// The first free conflict-copy name for `original` among `taken` (every name the folder holds
/// or will hold, on both sides). `None` only if no candidate is a valid name, which the bounds
/// above rule out; the caller then leaves the node alone and reports it.
#[must_use]
pub fn conflict_copy_name<S: BuildHasher>(
    original: &NodeName,
    kind: NodeKind,
    label: &ConflictLabel,
    taken: &HashSet<NodeName, S>,
) -> Option<NodeName> {
    let (stem, extension) = split_extension(original.as_str(), kind);
    let time = label.time;
    let stamp = format!(
        "{:04}-{:02}-{:02} {:02}{:02}{:02}",
        time.year, time.month, time.day, time.hour, time.minute, time.second
    );
    // Pigeonhole: among `taken.len() + 1` distinct candidates, one is free.
    (1..=taken.len() + 1).find_map(|attempt| {
        let number = if attempt == 1 {
            String::new()
        } else {
            format!(" {attempt}")
        };
        let marker = format!(
            " (conflicted copy {} {stamp}{number})",
            label.device.as_str()
        );
        let budget = MAX_NAME_BYTES.saturating_sub(marker.len() + extension.len());
        let candidate = format!(
            "{}{marker}{extension}",
            truncate_at_char_boundary(stem, budget)
        );
        NodeName::new(candidate)
            .ok()
            .filter(|name| !taken.contains(name))
    })
}

/// A hidden, free name to park a node under while a cycle of renames (two names swapped) is
/// undone: `.pdrive-swap-1-<name>`.
#[must_use]
pub fn swap_name<S: BuildHasher>(
    original: &NodeName,
    taken: &HashSet<NodeName, S>,
) -> Option<NodeName> {
    (1..=taken.len() + 1).find_map(|attempt| {
        NodeName::new(swap_candidate(original, attempt))
            .ok()
            .filter(|name| !taken.contains(name))
    })
}

fn swap_candidate(original: &NodeName, attempt: usize) -> String {
    let prefix = format!(".pdrive-swap-{attempt}-");
    let budget = MAX_NAME_BYTES.saturating_sub(prefix.len());
    format!(
        "{prefix}{}",
        truncate_at_char_boundary(original.as_str(), budget)
    )
}

/// Whether `name` has the marker [`conflict_copy_name`] puts in a conflict copy's name
/// (` (conflicted copy <device> YYYY-MM-DD HHMMSS[ N])`), whatever the device: `pdrive
/// filestatus` shows such a file as `conflict`, so that the user knows to look at it. Copies made
/// by another device running pdrive count too; a name with the same words but no time stamp is
/// not taken for one.
#[must_use]
pub fn is_conflict_copy_name(name: &NodeName) -> bool {
    const MARKER: &str = " (conflicted copy ";
    let text = name.as_str();
    // Any closing parenthesis after the marker may end it: the device name may hold some.
    let mut candidates = text.match_indices(MARKER).flat_map(|(start, _)| {
        let rest = text.get(start + MARKER.len()..).unwrap_or("");
        rest.match_indices(')')
            .filter_map(move |(close, _)| rest.get(..close))
    });
    candidates.any(|inside| {
        // `<device> <date> <time>[ <number>]`: the device itself may hold spaces, so the stamp
        // is read from the end.
        let mut words: Vec<&str> = inside.rsplit(' ').collect();
        if words.first().is_some_and(|word| {
            !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit()) && word.len() < 6
        }) {
            words.remove(0);
        }
        let shape = |word: &str, pattern: &str| {
            word.len() == pattern.len()
                && word.bytes().zip(pattern.bytes()).all(|(byte, expected)| {
                    if expected == b'9' {
                        byte.is_ascii_digit()
                    } else {
                        byte == expected
                    }
                })
        };
        matches!(
            words.as_slice(),
            [time, date, device, ..]
                if shape(time, "999999") && shape(date, "9999-99-99") && !device.is_empty()
        )
    })
}

/// Whether `candidate` is one of the names [`swap_name`] gives `original`: a node parked there
/// is already out of the way, and needs no other parking name.
#[must_use]
pub fn is_swap_name_of(candidate: &NodeName, original: &NodeName) -> bool {
    let Some(rest) = candidate.as_str().strip_prefix(".pdrive-swap-") else {
        return false;
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    rest.get(..digits)
        .and_then(|digits| digits.parse::<usize>().ok())
        .is_some_and(|attempt| {
            attempt > 0 && swap_candidate(original, attempt) == candidate.as_str()
        })
}
