//! Wall-clock dates as meeting packages store them: whole seconds in UTC,
//! written as RFC 3339 (`2026-11-08T14:03:12Z`). The parser also takes an
//! offset and a fraction of a second, so it reads what other writers wrote.
//!
//! A [`Day`] is a date on the calendar with no time or zone, as an action
//! item is due: written `2026-11-14`, and read from what a person types or
//! says ([`Day::read`]).

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// A moment, to the second, in UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Timestamp {
    /// Seconds since 1970-01-01T00:00:00Z.
    seconds: i64,
}

const DAY: i64 = 86_400;

impl Timestamp {
    pub const fn from_unix(seconds: i64) -> Self {
        Timestamp { seconds }
    }

    pub const fn unix(self) -> i64 {
        self.seconds
    }

    /// The same moment's wall time `seconds` east of UTC, for reading a
    /// local date with [`civil`](Self::civil).
    pub const fn shifted(self, seconds: i64) -> Self {
        Timestamp {
            seconds: self.seconds + seconds,
        }
    }

    /// The second `time` falls in (from a [`crate::clock::Clock`]'s `wall`).
    pub fn from_system(time: SystemTime) -> Self {
        let seconds = match time.duration_since(UNIX_EPOCH) {
            Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
            Err(before) => {
                let before = before.duration();
                // -0.5 s is in the second that starts at -1.
                let whole = i64::try_from(before.as_secs()).unwrap_or(i64::MAX);
                -whole - i64::from(before.subsec_nanos() > 0)
            }
        };
        Timestamp { seconds }
    }

    pub fn to_system(self) -> SystemTime {
        if self.seconds >= 0 {
            UNIX_EPOCH + Duration::from_secs(self.seconds.unsigned_abs())
        } else {
            UNIX_EPOCH - Duration::from_secs(self.seconds.unsigned_abs())
        }
    }

    /// Reads `YYYY-MM-DDTHH:MM:SS`, optional fractional seconds (dropped),
    /// then `Z` or an offset `±HH:MM`.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        let number = |range: std::ops::Range<usize>| -> Option<i64> {
            let digits = text.get(range)?;
            digits
                .bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| digits.parse().ok())?
        };
        if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[13] != b':' {
            return None;
        }
        if !matches!(bytes[10], b'T' | b't' | b' ') || bytes[16] != b':' {
            return None;
        }
        let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
        let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
        if !(1..=12).contains(&month)
            || day < 1
            || day > days_in_month(year, month)
            || hour > 23
            || minute > 59
            || second > 60
        {
            return None;
        }
        let mut rest = &text[19..];
        if let Some(fraction) = rest.strip_prefix('.') {
            let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return None;
            }
            rest = &fraction[digits..];
        }
        let offset = match rest {
            "Z" | "z" => 0,
            _ => {
                let sign = match rest.as_bytes().first()? {
                    b'+' => 1,
                    b'-' => -1,
                    _ => return None,
                };
                let zone = rest.get(1..)?;
                let (hours, minutes) = zone.split_once(':')?;
                if hours.len() != 2 || minutes.len() != 2 {
                    return None;
                }
                let (hours, minutes): (i64, i64) = (hours.parse().ok()?, minutes.parse().ok()?);
                sign * (hours * 3_600 + minutes * 60)
            }
        };
        let seconds =
            days_from_civil(year, month, day) * DAY + hour * 3_600 + minute * 60 + second.min(59)
                - offset;
        Some(Timestamp { seconds })
    }

    /// `(year, month, day, hour, minute, second)` in UTC. Shift the
    /// timestamp by a UTC offset first for a local date.
    pub fn civil(self) -> (i64, i64, i64, i64, i64, i64) {
        let days = self.seconds.div_euclid(DAY);
        let of_day = self.seconds.rem_euclid(DAY);
        let (year, month, day) = civil_from_days(days);
        (
            year,
            month,
            day,
            of_day / 3_600,
            of_day / 60 % 60,
            of_day % 60,
        )
    }

    /// `2026-11-08 14:03 UTC`: how the CLI shows a meeting's date.
    pub fn short(self) -> String {
        let (year, month, day, hour, minute, _) = self.civil();
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
    }
}

impl fmt::Display for Timestamp {
    /// RFC 3339 in UTC: `2026-11-08T14:03:12Z`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day, hour, minute, second) = self.civil();
        write!(
            f,
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
        )
    }
}

impl Serialize for Timestamp {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Timestamp::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("{text:?} is not an RFC 3339 date")))
    }
}

/// A date on the calendar, with no time of day or zone: when an action
/// item is due. Written and read as `YYYY-MM-DD`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day {
    /// Days since 1970-01-01.
    days: i64,
}

/// Month names as typed or said, English and Danish, full or cut to three
/// letters (and "sept"), by month number.
const MONTH_WORDS: [&[&str]; 12] = [
    &["january", "januar", "jan"],
    &["february", "februar", "feb"],
    &["march", "marts", "mar"],
    &["april", "apr"],
    &["may", "maj"],
    &["june", "juni", "jun"],
    &["july", "juli", "jul"],
    &["august", "aug"],
    &["september", "sept", "sep"],
    &["october", "oktober", "oct", "okt"],
    &["november", "nov"],
    &["december", "dec"],
];

/// Weekday names, English and Danish, from Monday; English also cut to
/// three letters.
const WEEKDAY_WORDS: [&[&str]; 7] = [
    &["monday", "mandag", "mon"],
    &["tuesday", "tirsdag", "tue", "tues"],
    &["wednesday", "onsdag", "wed"],
    &["thursday", "torsdag", "thu", "thurs"],
    &["friday", "fredag", "fri"],
    &["saturday", "lørdag", "sat"],
    &["sunday", "søndag", "sun"],
];

/// Words before a date that leave it the same date: "by Friday", "on the
/// 14th", "senest fredag".
const LEAD_WORDS: [&str; 7] = ["by", "on", "this", "due", "the", "på", "senest"];

impl Day {
    /// The date `year-month-day`; `None` when there is no such date.
    pub fn from_civil(year: i64, month: i64, day: i64) -> Option<Day> {
        ((1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month)).then(|| Day {
            days: days_from_civil(year, month, day),
        })
    }

    /// The date of a local timestamp (one shifted to local time).
    pub fn of(local: Timestamp) -> Day {
        Day {
            days: local.seconds.div_euclid(DAY),
        }
    }

    /// `(year, month, day)`.
    pub fn civil(self) -> (i64, i64, i64) {
        civil_from_days(self.days)
    }

    /// 0 for Monday to 6 for Sunday.
    pub fn weekday(self) -> usize {
        // 1970-01-01 was a Thursday.
        usize::try_from((self.days + 3).rem_euclid(7)).unwrap_or(0)
    }

    /// The date `days` later (earlier when negative).
    pub const fn plus(self, days: i64) -> Day {
        Day {
            days: self.days + days,
        }
    }

    /// The date `text` names, as a person types or says one, counted from
    /// `from` (the day it was said, or today): `2026-11-14`; `14 Nov`,
    /// `14. november 2026`, `Nov 14th`; today, tomorrow, `i dag`, `i
    /// morgen`; a weekday, the first one after `from`. A date without a
    /// year is the first such date from `from` on. A word such as "by" or
    /// "on" in front changes nothing. `None` for anything else, as "next
    /// week" or "end of Q1", which name no one date.
    pub fn read(text: &str, from: Day) -> Option<Day> {
        let lower = text.trim().trim_end_matches(['.', ',']).to_lowercase();
        let mut words: Vec<&str> = lower
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|w| !w.is_empty())
            .collect();
        while words.len() > 1 && LEAD_WORDS.contains(&words[0]) {
            words.remove(0);
        }
        match words.as_slice() {
            ["today"] | ["i", "dag"] => return Some(from),
            ["tomorrow"] | ["i", "morgen"] => return Some(from.plus(1)),
            [word] => {
                if let Some(weekday) = WEEKDAY_WORDS.iter().position(|w| w.contains(word)) {
                    let ahead = (weekday + 7 - from.weekday()) % 7;
                    let ahead = if ahead == 0 { 7 } else { ahead };
                    return Some(from.plus(i64::try_from(ahead).unwrap_or(7)));
                }
                if let Some(day) = Self::iso(word) {
                    return Some(day);
                }
            }
            _ => {}
        }
        let number = |word: &str| -> Option<i64> {
            let digits = word
                .trim_end_matches('.')
                .trim_end_matches(['s', 't', 'n', 'd', 'r', 'h']);
            (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
                .then(|| digits.parse().ok())
                .flatten()
        };
        let month = |word: &str| -> Option<i64> {
            let word = word.trim_end_matches('.');
            let index = MONTH_WORDS.iter().position(|m| m.contains(&word))?;
            i64::try_from(index + 1).ok()
        };
        // Each word as a number and as a month: "14 Nov", "Nov 14", either
        // with a year after.
        let read: Vec<(Option<i64>, Option<i64>)> =
            words.iter().map(|w| (number(w), month(w))).collect();
        let (day, month, year) = match read.as_slice() {
            [(Some(d), None), (None, Some(m))] | [(None, Some(m)), (Some(d), None)] => {
                (*d, *m, None)
            }
            [(Some(d), None), (None, Some(m)), (Some(y), None)]
            | [(None, Some(m)), (Some(d), None), (Some(y), None)]
                if *y >= 1_000 =>
            {
                (*d, *m, Some(*y))
            }
            _ => return None,
        };
        match year {
            Some(year) => Day::from_civil(year, month, day),
            None => {
                let (this_year, ..) = from.civil();
                let this = Day::from_civil(this_year, month, day);
                match this {
                    Some(this) if this >= from => Some(this),
                    _ => Day::from_civil(this_year + 1, month, day),
                }
            }
        }
    }

    /// `YYYY-MM-DD`.
    fn iso(text: &str) -> Option<Day> {
        let mut parts = text.split('-');
        let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() || year.len() != 4 || month.len() != 2 || day.len() != 2 {
            return None;
        }
        Day::from_civil(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?)
    }
}

impl fmt::Display for Day {
    /// `2026-11-14`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (year, month, day) = self.civil();
        write!(f, "{year:04}-{month:02}-{day:02}")
    }
}

impl Serialize for Day {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Day {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Day::iso(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("{text:?} is not a YYYY-MM-DD date")))
    }
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_from_march = (month + 9) % 12;
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The inverse of [`days_from_civil`].
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_writes_and_reads_rfc3339_in_utc() {
        // 2026-11-08T14:03:12Z, worked out by hand: 20,765 days after 1970.
        let moment = Timestamp::from_unix(20_765 * DAY + 14 * 3_600 + 3 * 60 + 12);
        assert_eq!(moment.to_string(), "2026-11-08T14:03:12Z");
        assert_eq!(Timestamp::parse("2026-11-08T14:03:12Z"), Some(moment));
        assert_eq!(moment.short(), "2026-11-08 14:03 UTC");
    }

    #[test]
    fn timestamp_reads_what_other_writers_write() {
        let utc = Timestamp::parse("2024-02-29T23:59:59Z").unwrap();
        assert_eq!(utc.to_string(), "2024-02-29T23:59:59Z", "a leap day");
        assert_eq!(
            Timestamp::parse("2024-03-01T01:59:59.250+02:00"),
            Some(utc),
            "an offset and a fraction"
        );
        assert_eq!(Timestamp::parse("1969-12-31T23:59:59Z").unwrap().unix(), -1);
        for bad in [
            "",
            "2024-02-30T00:00:00Z",
            "2024-13-01T00:00:00Z",
            "2024-01-01T00:00:00",
            "2024-01-01T00:00:00.Z",
            "2024-01-01T00:00:00+0200",
        ] {
            assert_eq!(Timestamp::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn timestamp_round_trips_through_system_time_to_the_second() {
        let time = UNIX_EPOCH + Duration::from_millis(1_762_610_592_750);
        let moment = Timestamp::from_system(time);
        assert_eq!(moment.unix(), 1_762_610_592);
        assert_eq!(
            moment.to_system(),
            UNIX_EPOCH + Duration::from_secs(1_762_610_592)
        );
        let before = UNIX_EPOCH - Duration::from_millis(500);
        assert_eq!(Timestamp::from_system(before).unix(), -1);
    }

    #[test]
    fn day_reads_dates_as_typed_or_said_from_the_day_they_were() {
        // A Wednesday.
        let from = Day::from_civil(2026, 11, 11).unwrap();
        assert_eq!(from.weekday(), 2);
        let day = |y, m, d| Day::from_civil(y, m, d);
        for (text, expected) in [
            ("2026-11-14", day(2026, 11, 14)),
            ("14 Nov", day(2026, 11, 14)),
            ("Nov 14th", day(2026, 11, 14)),
            ("14. november 2027", day(2027, 11, 14)),
            ("November 14, 2026", day(2026, 11, 14)),
            ("the 3rd of", None),
            // A date without a year that has passed is next year's.
            ("3 Jan", day(2027, 1, 3)),
            ("11 nov", day(2026, 11, 11)),
            ("10 nov", day(2027, 11, 10)),
            ("today", Some(from)),
            ("Tomorrow", day(2026, 11, 12)),
            ("i morgen", day(2026, 11, 12)),
            ("by Friday", day(2026, 11, 13)),
            ("on Friday.", day(2026, 11, 13)),
            ("senest fredag", day(2026, 11, 13)),
            // The weekday it is said on is the one after.
            ("Wednesday", day(2026, 11, 18)),
            ("mon", day(2026, 11, 16)),
            ("next week", None),
            ("end of Q1", None),
            ("before the supplier call", None),
            ("31 Feb", None),
            ("2026-02-30", None),
            ("14 Nov 26", None),
            ("", None),
        ] {
            assert_eq!(Day::read(text, from), expected, "{text:?}");
        }
    }

    #[test]
    fn day_writes_and_reads_as_year_month_day() {
        let day = Day::from_civil(2024, 2, 29).unwrap();
        assert_eq!(day.to_string(), "2024-02-29");
        assert_eq!(serde_json::to_string(&day).unwrap(), r#""2024-02-29""#);
        assert_eq!(serde_json::from_str::<Day>(r#""2024-02-29""#).unwrap(), day);
        assert!(serde_json::from_str::<Day>(r#""29 Feb""#).is_err());
        assert_eq!(Day::of(Timestamp::from_unix(19_782 * DAY + 5)), day);
        assert_eq!(day.plus(1).civil(), (2024, 3, 1));
    }
}
