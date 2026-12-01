//! The machine's local time, for the names of conflict copies and the `DeletionDate=` of the XDG
//! trash (decision of ticket 014, inherited from tickets 010 and 013): read from the zone file
//! the system uses, `/etc/localtime` (`TZif`, RFC 8536), without a date library. Its transitions
//! give the offset up to the last one; after it, the POSIX TZ rule of its footer
//! (`CET-1CEST,M3.5.0,M10.5.0/3`). A zone that cannot be read or understood falls back to UTC:
//! the names stay valid, only the hour is off.
//!
//! Pure: the caller reads the file and the clock.

use pdrive_engine::ConflictTime;

/// Where the system keeps its zone.
pub const SYSTEM_ZONE_FILE: &str = "/etc/localtime";

/// Days since 1970-01-01 in the proleptic Gregorian calendar (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year.rem_euclid(400);
    let shifted_month = i64::from((month + 9) % 12);
    let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `(year, month, day)` of a day count since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    // Both are small by construction (1..=31 and 1..=12).
    let day = u32::try_from(day_of_year - (153 * shifted_month + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    })
    .unwrap_or(1);
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The civil date and time of `unix_seconds` shifted by `offset` seconds.
#[must_use]
pub fn civil_time(unix_seconds: i64, offset: i64) -> Option<ConflictTime> {
    let local = unix_seconds.checked_add(offset)?;
    let (year, month, day) = civil_from_days(local.div_euclid(86_400));
    let second_of_day = local.rem_euclid(86_400);
    ConflictTime::new(
        u16::try_from(year).ok()?,
        u8::try_from(month).ok()?,
        u8::try_from(day).ok()?,
        u8::try_from(second_of_day / 3600).ok()?,
        u8::try_from(second_of_day % 3600 / 60).ok()?,
        u8::try_from(second_of_day % 60).ok()?,
    )
    .ok()
}

// =============================================================================================
// POSIX TZ rules (the footer of TZif version 2 and later)
// =============================================================================================

/// The day a change of offset happens, in a year.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleDate {
    /// `Jn`: day 1 to 365, February 29 never counted.
    Julian(u32),
    /// `n`: day 0 to 365, February 29 counted.
    Ordinal(u32),
    /// `Mm.w.d`: day `d` (0 = Sunday) of week `w` (5 = the last) of month `m`.
    MonthWeekDay { month: u32, week: u32, weekday: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Transition {
    date: RuleDate,
    /// Seconds after local midnight (may be negative or beyond a day, `TZif` version 3).
    time: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DaylightRule {
    /// Seconds east of UTC during daylight saving time.
    offset: i64,
    start: Transition,
    end: Transition,
}

/// A POSIX TZ string: standard offset, and the daylight saving rule if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PosixZone {
    /// Seconds east of UTC.
    standard: i64,
    daylight: Option<DaylightRule>,
}

/// A cursor over the TZ string.
struct Parser<'a> {
    rest: &'a [u8],
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.rest.first().copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.rest = self.rest.get(1..).unwrap_or(&[]);
            true
        } else {
            false
        }
    }

    /// `CET`, or `<+03>`.
    fn name(&mut self) -> Option<()> {
        if self.eat(b'<') {
            while !self.eat(b'>') {
                self.peek()?;
                self.rest = self.rest.get(1..)?;
            }
            return Some(());
        }
        let length = self
            .rest
            .iter()
            .take_while(|byte| byte.is_ascii_alphabetic())
            .count();
        if length < 3 {
            return None;
        }
        self.rest = self.rest.get(length..)?;
        Some(())
    }

    fn number(&mut self) -> Option<i64> {
        let length = self
            .rest
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let digits = std::str::from_utf8(self.rest.get(..length)?).ok()?;
        self.rest = self.rest.get(length..)?;
        digits.parse().ok()
    }

    /// `[+-]hh[:mm[:ss]]`, in seconds. RFC 8536 § 3.3.1 bounds the hours to 167 (a week less an
    /// hour, for the transition times of version 3); beyond, the footer is not one pdrive
    /// understands, and the offsets it would give could not be added to a time.
    fn duration(&mut self) -> Option<i64> {
        let sign = if self.eat(b'-') {
            -1
        } else {
            self.eat(b'+');
            1
        };
        let hours = self.number()?;
        let (minutes, seconds) = if self.eat(b':') {
            let minutes = self.number()?;
            let seconds = if self.eat(b':') { self.number()? } else { 0 };
            (minutes, seconds)
        } else {
            (0, 0)
        };
        if hours > 167 || minutes > 59 || seconds > 59 {
            return None;
        }
        Some(sign * (hours * 3600 + minutes * 60 + seconds))
    }

    fn transition(&mut self) -> Option<Transition> {
        let date = if self.eat(b'M') {
            let month = u32::try_from(self.number()?).ok()?;
            self.eat(b'.').then_some(())?;
            let week = u32::try_from(self.number()?).ok()?;
            self.eat(b'.').then_some(())?;
            let weekday = u32::try_from(self.number()?).ok()?;
            ((1..=12).contains(&month) && (1..=5).contains(&week) && weekday <= 6).then_some(())?;
            RuleDate::MonthWeekDay {
                month,
                week,
                weekday,
            }
        } else if self.eat(b'J') {
            let day = u32::try_from(self.number()?).ok()?;
            (1..=365).contains(&day).then_some(())?;
            RuleDate::Julian(day)
        } else {
            let day = u32::try_from(self.number()?).ok()?;
            (day <= 365).then_some(())?;
            RuleDate::Ordinal(day)
        };
        let time = if self.eat(b'/') {
            self.duration()?
        } else {
            2 * 3600
        };
        Some(Transition { date, time })
    }
}

/// `std offset [dst [offset] [,start[/time],end[/time]]]`. POSIX offsets are west of UTC
/// (`CET-1` is one hour east).
fn parse_posix(text: &[u8]) -> Option<PosixZone> {
    let mut parser = Parser { rest: text };
    parser.name()?;
    let standard = -parser.duration()?;
    if parser.peek().is_none() {
        return Some(PosixZone {
            standard,
            daylight: None,
        });
    }
    parser.name()?;
    let offset = match parser.peek() {
        Some(b',') | None => standard.checked_add(3600)?,
        Some(_) => -parser.duration()?,
    };
    // A daylight name without a rule: POSIX leaves the rule to the implementation; take none.
    if !parser.eat(b',') {
        return parser.peek().is_none().then_some(PosixZone {
            standard,
            daylight: None,
        });
    }
    let start = parser.transition()?;
    parser.eat(b',').then_some(())?;
    let end = parser.transition()?;
    parser.peek().is_none().then_some(PosixZone {
        standard,
        daylight: Some(DaylightRule { offset, start, end }),
    })
}

/// Days since 1970-01-01 of the rule's date in `year`.
fn rule_day(year: i64, date: RuleDate) -> i64 {
    let january_first = days_from_civil(year, 1, 1);
    match date {
        RuleDate::Julian(day) => {
            // February 29 is never counted: from March on, a leap year has one more day.
            let leap_shift = i64::from(is_leap(year) && day >= 60);
            january_first + i64::from(day) - 1 + leap_shift
        }
        RuleDate::Ordinal(day) => january_first + i64::from(day),
        RuleDate::MonthWeekDay {
            month,
            week,
            weekday,
        } => {
            let first = days_from_civil(year, month, 1);
            // 1970-01-01 was a Thursday (4).
            let first_weekday = (first + 4).rem_euclid(7);
            let mut day = first
                + (i64::from(weekday) - first_weekday).rem_euclid(7)
                + 7 * (i64::from(week) - 1);
            let last = first + i64::from(days_in_month(year, month)) - 1;
            while day > last {
                day -= 7;
            }
            day
        }
    }
}

impl PosixZone {
    fn offset_at(&self, unix_seconds: i64) -> i64 {
        match self.daylight {
            Some(rule) if self.in_daylight(&rule, unix_seconds) == Some(true) => rule.offset,
            // A time so far from now that the rule's dates leave the integers: standard time.
            Some(_) | None => self.standard,
        }
    }

    /// Whether `unix_seconds` falls in the daylight saving time of `rule`; `None` when its
    /// year's dates cannot be computed.
    fn in_daylight(&self, rule: &DaylightRule, unix_seconds: i64) -> Option<bool> {
        let (year, _, _) =
            civil_from_days(unix_seconds.checked_add(self.standard)?.div_euclid(86_400));
        // Both changes happen at a local time: the start in standard time, the end in daylight
        // saving time.
        let start = rule_day(year, rule.start.date)
            .checked_mul(86_400)?
            .checked_add(rule.start.time)?
            .checked_sub(self.standard)?;
        let end = rule_day(year, rule.end.date)
            .checked_mul(86_400)?
            .checked_add(rule.end.time)?
            .checked_sub(rule.offset)?;
        Some(if start < end {
            (start..end).contains(&unix_seconds)
        } else {
            !(end..start).contains(&unix_seconds)
        })
    }
}

// =============================================================================================
// TZif
// =============================================================================================

/// A time zone: the offsets of its past transitions, and the rule after them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zone {
    /// Transition times (Unix seconds, ascending) and the offset from each on.
    transitions: Vec<(i64, i64)>,
    /// Before the first transition.
    initial: i64,
    /// After the last one; `None`: the last offset stays.
    rule: Option<PosixZone>,
}

impl Zone {
    #[must_use]
    pub fn utc() -> Self {
        Self {
            transitions: Vec::new(),
            initial: 0,
            rule: None,
        }
    }

    /// From the bytes of a `TZif` file; `None` if they are not one pdrive understands.
    #[must_use]
    pub fn from_tzif(bytes: &[u8]) -> Option<Self> {
        let header = |at: usize| -> Option<(u8, [usize; 6])> {
            let block = bytes.get(at..at.checked_add(44)?)?;
            if block.get(..4)? != b"TZif" {
                return None;
            }
            let version = *block.get(4)?;
            let mut counts = [0_usize; 6];
            for (index, count) in counts.iter_mut().enumerate() {
                let start = 20 + 4 * index;
                let raw: [u8; 4] = block.get(start..start + 4)?.try_into().ok()?;
                *count = usize::try_from(u32::from_be_bytes(raw)).ok()?;
            }
            Some((version, counts))
        };
        let (version, counts) = header(0)?;
        let block_size = |counts: [usize; 6], time_size: usize| -> Option<usize> {
            let [
                utc_count,
                std_count,
                leap_count,
                time_count,
                type_count,
                char_count,
            ] = counts;
            time_count
                .checked_mul(time_size + 1)?
                .checked_add(type_count.checked_mul(6)?)?
                .checked_add(char_count)?
                .checked_add(leap_count.checked_mul(time_size + 4)?)?
                .checked_add(std_count)?
                .checked_add(utc_count)
        };
        // Version 1 has 32-bit times only; later versions repeat the data with 64-bit times,
        // then a footer.
        let (data_at, counts, time_size) = if version >= b'2' {
            let second = 44_usize.checked_add(block_size(counts, 4)?)?;
            let (_, counts) = header(second)?;
            (second + 44, counts, 8)
        } else {
            (44, counts, 4)
        };
        let [_, _, _, time_count, type_count, _] = counts;
        if type_count == 0 {
            return None;
        }
        let data = bytes.get(data_at..data_at.checked_add(block_size(counts, time_size)?)?)?;
        let time = |index: usize| -> Option<i64> {
            let start = index.checked_mul(time_size)?;
            let raw = data.get(start..start + time_size)?;
            Some(if time_size == 8 {
                i64::from_be_bytes(raw.try_into().ok()?)
            } else {
                i64::from(i32::from_be_bytes(raw.try_into().ok()?))
            })
        };
        let types_at = time_count.checked_mul(time_size)?;
        let infos_at = types_at.checked_add(time_count)?;
        let offset_of = |kind: usize| -> Option<i64> {
            let start = infos_at.checked_add(kind.checked_mul(6)?)?;
            let raw: [u8; 4] = data.get(start..start + 4)?.try_into().ok()?;
            Some(i64::from(i32::from_be_bytes(raw)))
        };
        let mut transitions = Vec::with_capacity(time_count);
        for index in 0..time_count {
            let kind = usize::from(*data.get(types_at + index)?);
            if kind >= type_count {
                return None;
            }
            transitions.push((time(index)?, offset_of(kind)?));
        }
        // RFC 8536 § 3.2: the first type is the one before the first transition.
        let initial = offset_of(0)?;
        let rule = if version >= b'2' {
            let footer = bytes.get(data_at + data.len()..)?;
            let footer = footer.strip_prefix(b"\n")?;
            let end = footer.iter().position(|&byte| byte == b'\n')?;
            let text = footer.get(..end)?;
            if text.is_empty() {
                None
            } else {
                Some(parse_posix(text)?)
            }
        } else {
            None
        };
        Some(Self {
            transitions,
            initial,
            rule,
        })
    }

    /// Seconds east of UTC at `unix_seconds`.
    #[must_use]
    pub fn offset_at(&self, unix_seconds: i64) -> i64 {
        let passed = self
            .transitions
            .partition_point(|(at, _)| *at <= unix_seconds);
        match (
            passed
                .checked_sub(1)
                .and_then(|last| self.transitions.get(last)),
            &self.rule,
        ) {
            (Some(_), Some(rule)) if passed == self.transitions.len() => {
                rule.offset_at(unix_seconds)
            }
            (Some((_, offset)), _) => *offset,
            (None, Some(rule)) if self.transitions.is_empty() => rule.offset_at(unix_seconds),
            (None, _) => self.initial,
        }
    }

    /// The local civil time at `unix_seconds`; UTC if the offset leaves the calendar.
    #[must_use]
    pub fn local_time(&self, unix_seconds: i64) -> Option<ConflictTime> {
        civil_time(unix_seconds, self.offset_at(unix_seconds))
            .or_else(|| civil_time(unix_seconds, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(year: i64, month: u32, day: u32, hour: i64, minute: i64) -> i64 {
        days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60
    }

    fn time(text: &str) -> ConflictTime {
        let parts: Vec<u8> = text
            .split(|character: char| !character.is_ascii_digit())
            .skip(1)
            .map(|part| part.parse().unwrap())
            .collect();
        let year: u16 = text[..4].parse().unwrap();
        ConflictTime::new(year, parts[0], parts[1], parts[2], parts[3], parts[4]).unwrap()
    }

    #[test]
    fn central_europe_changes_on_the_last_sundays_of_march_and_october() {
        let paris = parse_posix(b"CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        // 2026: daylight saving time from 29 March 01:00 UTC to 25 October 01:00 UTC.
        assert_eq!(paris.offset_at(at(2026, 3, 29, 0, 59)), 3600);
        assert_eq!(paris.offset_at(at(2026, 3, 29, 1, 0)), 7200);
        assert_eq!(paris.offset_at(at(2026, 10, 25, 0, 59)), 7200);
        assert_eq!(paris.offset_at(at(2026, 10, 25, 1, 0)), 3600);
        assert_eq!(paris.offset_at(at(2026, 11, 28, 12, 0)), 3600);
    }

    #[test]
    fn other_rules_and_hemispheres() {
        let new_york = parse_posix(b"EST5EDT,M3.2.0,M11.1.0").unwrap();
        // 2026: from 8 March 07:00 UTC to 1 November 06:00 UTC.
        assert_eq!(new_york.offset_at(at(2026, 3, 8, 6, 59)), -5 * 3600);
        assert_eq!(new_york.offset_at(at(2026, 3, 8, 7, 0)), -4 * 3600);
        assert_eq!(new_york.offset_at(at(2026, 11, 1, 5, 59)), -4 * 3600);
        assert_eq!(new_york.offset_at(at(2026, 11, 1, 6, 0)), -5 * 3600);
        let sydney = parse_posix(b"AEST-10AEDT,M10.1.0,M4.1.0/3").unwrap();
        assert_eq!(sydney.offset_at(at(2026, 1, 15, 0, 0)), 11 * 3600);
        assert_eq!(sydney.offset_at(at(2026, 6, 15, 0, 0)), 10 * 3600);
        assert_eq!(sydney.offset_at(at(2026, 12, 15, 0, 0)), 11 * 3600);
        let kolkata = parse_posix(b"IST-5:30").unwrap();
        assert_eq!(kolkata.offset_at(at(2026, 6, 1, 0, 0)), 19_800);
        let quoted = parse_posix(b"<+03>-3").unwrap();
        assert_eq!(quoted.offset_at(at(2026, 6, 1, 0, 0)), 3 * 3600);
        let julian = parse_posix(b"XST-1XDT,J60/0,J300/0").unwrap();
        // J60 is 1 March, leap year or not.
        assert_eq!(julian.offset_at(at(2028, 2, 29, 12, 0)), 3600);
        assert_eq!(julian.offset_at(at(2028, 3, 1, 0, 0)), 7200);
        for broken in [
            &b""[..],
            b"CET",
            b"CET-1CEST,M3.5.0",
            b"CET-1CEST,M13.5.0,M10.5.0",
        ] {
            assert_eq!(parse_posix(broken), None, "{broken:?}");
        }
    }

    /// A `TZif` version 2 file: two transitions (to daylight saving time and back in 2025),
    /// then the footer's rule.
    fn paris_tzif() -> Vec<u8> {
        let transitions = [at(2025, 3, 30, 1, 0), at(2025, 10, 26, 1, 0)];
        let mut file = Vec::new();
        let header = |file: &mut Vec<u8>, time_count: u32| {
            file.extend_from_slice(b"TZif2");
            file.extend_from_slice(&[0; 15]);
            // isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt
            for count in [0, 0, 0, time_count, 2, 9] {
                file.extend_from_slice(&u32::to_be_bytes(count));
            }
        };
        let types = |file: &mut Vec<u8>| {
            file.extend_from_slice(&3600_i32.to_be_bytes());
            file.extend_from_slice(&[0, 0]);
            file.extend_from_slice(&7200_i32.to_be_bytes());
            file.extend_from_slice(&[1, 4]);
            file.extend_from_slice(b"CET\0CEST\0");
        };
        header(&mut file, 2);
        for transition in transitions {
            file.extend_from_slice(&i32::try_from(transition).unwrap().to_be_bytes());
        }
        file.extend_from_slice(&[1, 0]);
        types(&mut file);
        header(&mut file, 2);
        for transition in transitions {
            file.extend_from_slice(&transition.to_be_bytes());
        }
        file.extend_from_slice(&[1, 0]);
        types(&mut file);
        file.extend_from_slice(b"\nCET-1CEST,M3.5.0,M10.5.0/3\n");
        file
    }

    #[test]
    fn a_zone_file_gives_its_transitions_then_its_rule() {
        let zone = Zone::from_tzif(&paris_tzif()).unwrap();
        assert_eq!(zone.offset_at(at(2025, 1, 1, 0, 0)), 3600);
        assert_eq!(zone.offset_at(at(2025, 7, 1, 0, 0)), 7200);
        // After the last transition, the footer's rule.
        assert_eq!(zone.offset_at(at(2026, 7, 1, 0, 0)), 7200);
        assert_eq!(
            zone.local_time(at(2026, 11, 28, 14, 30) + 5),
            Some(time("2026-11-28 15:30:05"))
        );
        assert_eq!(
            zone.local_time(at(2026, 12, 31, 23, 30)),
            Some(time("2027-01-01 00:30:00"))
        );
    }

    #[test]
    fn what_is_not_a_zone_file_is_refused() {
        let file = paris_tzif();
        assert_eq!(Zone::from_tzif(b"not a zone"), None);
        assert_eq!(Zone::from_tzif(&file[..60]), None);
        assert_eq!(Zone::from_tzif(&file[..file.len() - 1]), None);
    }

    #[test]
    fn offsets_beyond_a_week_are_refused_and_far_times_never_overflow() {
        // RFC 8536 § 3.3.1: at most 167 hours.
        assert_eq!(
            parse_posix(b"XST-167").map(|zone| zone.standard),
            Some(167 * 3600)
        );
        for broken in [
            &b"XST-168"[..],
            b"XST-1:60",
            b"XST-1:00:60",
            // An offset that the daylight saving hour would push past the integers.
            b"XST-2562047788015215XDT",
            b"XST-1XDT,M3.5.0/168,M10.5.0",
        ] {
            assert_eq!(parse_posix(broken), None, "{broken:?}");
        }
        let paris = parse_posix(b"CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        assert_eq!(paris.offset_at(i64::MAX), 3600);
        assert_eq!(paris.offset_at(i64::MIN), 3600);
        let far = parse_posix(b"XST-167XDT-167,M3.5.0/167,M10.5.0/-167").unwrap();
        assert_eq!(far.offset_at(i64::MAX), 167 * 3600);
        assert_eq!(far.offset_at(i64::MIN), 167 * 3600);
    }

    #[test]
    fn utc_is_utc() {
        assert_eq!(
            Zone::utc().local_time(at(2026, 11, 28, 14, 30)),
            Some(time("2026-11-28 14:30:00"))
        );
    }
}
