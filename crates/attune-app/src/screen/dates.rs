//! Dates as the sidebar and a meeting's header show them, in local time.
//!
//! The groups: Today, Yesterday, Previous 7 Days, Previous
//! 30 Days, then one per month. Lengths follow Hex's meetings pane
//! (`length` in `src/rune_ui/meetings.rs`, anomalyco/hex@e8cbeb9).

use std::sync::Arc;

use attune_core::clock::{self, Clock};
use attune_core::date::{Day, Timestamp};
use attune_core::time::StreamTime;

const DAY: i64 = 86_400;

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// Local time: the wall clock, and the UTC offset in force at an instant.
#[derive(Clone)]
pub struct Calendar {
    clock: Arc<dyn Clock>,
    offset: fn(Timestamp) -> i64,
}

impl Calendar {
    pub fn new(clock: Arc<dyn Clock>, offset: fn(Timestamp) -> i64) -> Self {
        Calendar { clock, offset }
    }

    /// The system's clock and time zone.
    pub fn system() -> Self {
        Calendar::new(clock::system(), crate::shell::utc_offset)
    }

    pub fn now(&self) -> Timestamp {
        Timestamp::from_system(self.clock.wall())
    }

    /// The UTC offset in force at `at`, in seconds.
    pub fn utc_offset(&self, at: Timestamp) -> i64 {
        (self.offset)(at)
    }

    /// `at` moved to local time, to read its date and time of day.
    pub fn local(&self, at: Timestamp) -> Timestamp {
        at.shifted((self.offset)(at))
    }

    /// Today's local date, as days since 1970-01-01.
    pub fn today(&self) -> i64 {
        day_of(self.local(self.now()))
    }
}

/// A local timestamp's date, as days since 1970-01-01.
pub fn day_of(local: Timestamp) -> i64 {
    local.unix().div_euclid(DAY)
}

/// The Recents header a meeting from `local` sits under, `today` being the
/// local date now.
pub fn group(local: Timestamp, today: i64) -> String {
    let day = day_of(local);
    match today - day {
        ..=0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=7 => "Previous 7 Days".into(),
        8..=30 => "Previous 30 Days".into(),
        _ => {
            let (year, month, ..) = local.civil();
            format!("{} {year}", month_name(month))
        }
    }
}

/// `14:05`.
pub fn time_of_day(local: Timestamp) -> String {
    let (_, _, _, hour, minute, _) = local.civil();
    format!("{hour:02}:{minute:02}")
}

/// `Monday 3 November 2025, 14:05`: when a meeting began.
pub fn long_date(local: Timestamp) -> String {
    let (year, month, day, ..) = local.civil();
    let weekday = WEEKDAYS[(day_of(local) + 4).rem_euclid(7) as usize];
    format!(
        "{weekday} {day} {} {year}, {}",
        month_name(month),
        time_of_day(local)
    )
}

/// `Fri 13 Nov`, with the year when it is not `this_year`: an action
/// item's due date on its card.
pub fn short_day(day: Day, this_year: i64) -> String {
    let (year, month, date) = day.civil();
    let weekday = &WEEKDAYS[(day.weekday() + 1) % 7][..3];
    let month = &month_name(month)[..3];
    if year == this_year {
        format!("{weekday} {date} {month}")
    } else {
        format!("{weekday} {date} {month} {year}")
    }
}

/// `Friday 13 November 2026`: the date a due field names.
pub fn long_day(day: Day) -> String {
    let (year, month, date) = day.civil();
    let weekday = WEEKDAYS[(day.weekday() + 1) % 7];
    format!("{weekday} {date} {} {year}", month_name(month))
}

/// `13 Nov 2026`: a due date in its field, as `Day::read` reads it back.
pub fn field_day(day: Day) -> String {
    let (year, month, date) = day.civil();
    format!("{date} {} {year}", &month_name(month)[..3])
}

/// `42 min`, `1 h 05 min`, or `< 1 min` (Hex's `length`).
pub fn length(duration: StreamTime) -> String {
    let minutes = duration.as_micros() / 60_000_000;
    match minutes {
        0 => "< 1 min".into(),
        1..=59 => format!("{minutes} min"),
        _ => format!("{} h {:02} min", minutes / 60, minutes % 60),
    }
}

fn month_name(month: i64) -> &'static str {
    MONTHS[(month - 1).clamp(0, 11) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_read_short_on_a_card_long_under_a_field_and_back_from_the_field() {
        let friday = Day::from_civil(2026, 11, 13).unwrap();
        assert_eq!(short_day(friday, 2026), "Fri 13 Nov");
        assert_eq!(short_day(friday, 2025), "Fri 13 Nov 2026");
        assert_eq!(long_day(friday), "Friday 13 November 2026");
        assert_eq!(field_day(friday), "13 Nov 2026");
        let sunday = Day::from_civil(2026, 11, 15).unwrap();
        assert_eq!(long_day(sunday), "Sunday 15 November 2026");
        assert_eq!(Day::read(&field_day(friday), sunday), Some(friday));
    }

    fn at(text: &str) -> Timestamp {
        Timestamp::parse(text).unwrap()
    }

    #[test]
    fn group_names_recent_days_then_months() {
        let today = day_of(at("2026-11-09T09:00:00Z"));
        let cases = [
            ("2026-11-09T00:00:00Z", "Today"),
            ("2026-11-08T23:59:00Z", "Yesterday"),
            ("2026-11-07T10:00:00Z", "Previous 7 Days"),
            ("2026-11-02T10:00:00Z", "Previous 7 Days"),
            ("2026-11-01T10:00:00Z", "Previous 30 Days"),
            ("2026-10-10T10:00:00Z", "Previous 30 Days"),
            ("2026-10-09T10:00:00Z", "October 2026"),
            ("2025-01-31T10:00:00Z", "January 2025"),
        ];
        for (when, expected) in cases {
            assert_eq!(group(at(when), today), expected, "{when}");
        }
    }

    #[test]
    fn local_time_moves_the_date_across_midnight() {
        // 23:30 UTC is already tomorrow two hours east.
        let calendar = Calendar::new(clock::system(), |_| 2 * 3_600);
        let local = calendar.local(at("2026-11-08T23:30:00Z"));
        assert_eq!(time_of_day(local), "01:30");
        assert_eq!(day_of(local), day_of(at("2026-11-09T12:00:00Z")));
    }

    #[test]
    fn long_date_names_the_weekday() {
        assert_eq!(
            long_date(at("2026-11-09T14:05:00Z")),
            "Monday 9 November 2026, 14:05"
        );
        assert_eq!(
            long_date(at("1970-01-01T00:00:00Z")),
            "Thursday 1 January 1970, 00:00"
        );
    }

    #[test]
    fn length_rounds_down_to_minutes() {
        assert_eq!(length(StreamTime::from_millis(59_999)), "< 1 min");
        assert_eq!(length(StreamTime::from_millis(42 * 60_000 + 5)), "42 min");
        assert_eq!(length(StreamTime::from_millis(65 * 60_000)), "1 h 05 min");
    }
}
