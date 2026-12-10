//! A day on the calendar, with no time of day in it.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Datelike, NaiveDate, TimeZone};
use serde::{Deserialize, Serialize};

/// A day on the calendar: year, month, day, and nothing else.
///
/// A journal entry belongs to a *day*, not to an instant. Deriving a filename
/// from an instant is the bug where an entry written at 23:30 files itself
/// under tomorrow -- or under yesterday, for a reader in another timezone --
/// and it is a bug a type with no time of day in it cannot have.
///
/// The conversion to and from an instant is therefore explicit and takes a
/// timezone, so the one question with a real answer ("which day is it, here,
/// now") is asked once, at the one place that can answer it.
///
/// Ordering is chronological, which for a `yyyy-MM-dd` triple is also
/// lexicographic -- the property that lets a folder listing sort correctly as
/// filenames. (Field order matters for the derived `Ord`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CalendarDate {
    /// The year, unpadded. Years outside 0...9999 are not padded on output.
    pub year: i32,
    /// 1...12.
    pub month: u32,
    /// 1...31, not validated against the month's real length.
    pub day: u32,
}

impl CalendarDate {
    /// Makes a date from its parts, without validation.
    pub const fn new(year: i32, month: u32, day: u32) -> Self {
        Self { year, month, day }
    }

    /// `yyyy-MM-dd`.
    ///
    /// Built by hand rather than by a formatter, which would bring a locale and
    /// a timezone to a question that has neither.
    pub fn iso8601(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// Parses `yyyy-MM-dd`, strictly.
    ///
    /// Strictly means: exactly four digits, a hyphen, two digits, a hyphen, two
    /// digits, and nothing else. `2026-9-9` is rejected, because accepting it
    /// would make two different filenames mean the same day.
    pub fn parse_iso8601(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        let year = digits(&bytes[0..4])?;
        let month = digits(&bytes[5..7])?;
        let day = digits(&bytes[8..10])?;
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        Some(Self::new(year as i32, month, day))
    }

    /// The day `instant` falls on, in `zone`.
    pub fn from_instant<Tz: TimeZone>(instant: &DateTime<Tz>) -> Self {
        let naive = instant.date_naive();
        Self::new(naive.year(), naive.month(), naive.day())
    }

    /// The day an instant falls on, in the given timezone.
    pub fn in_zone<Tz: TimeZone>(instant: DateTime<chrono::Utc>, zone: &Tz) -> Self {
        Self::from_instant(&instant.with_timezone(zone))
    }

    /// Today, in the local timezone.
    pub fn today() -> Self {
        Self::from_instant(&chrono::Local::now())
    }

    /// Today, in `zone`.
    pub fn today_in<Tz: TimeZone>(zone: &Tz) -> Self {
        Self::in_zone(chrono::Utc::now(), zone)
    }

    /// The day as a `chrono` date, or `None` if it does not exist (30 February).
    pub fn naive(&self) -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(self.year, self.month, self.day)
    }

    /// Midnight at the start of this day in `zone`, or `None` if the day does
    /// not exist there (30 February, and the handful of real days skipped by a
    /// timezone transition).
    pub fn start_of_day<Tz: TimeZone>(&self, zone: &Tz) -> Option<DateTime<Tz>> {
        let midnight = self.naive()?.and_hms_opt(0, 0, 0)?;
        zone.from_local_datetime(&midnight).earliest()
    }

    /// The day `days` later (or earlier, for a negative count), if both exist.
    pub fn adding_days(&self, days: i64) -> Option<Self> {
        let moved = self.naive()?.checked_add_signed(chrono::Duration::days(days))?;
        Some(Self::new(moved.year(), moved.month(), moved.day()))
    }
}

/// Reads an all-digit slice as a number, or `None` if any byte is not a digit.
fn digits(slice: &[u8]) -> Option<u32> {
    slice.iter().try_fold(0u32, |value, byte| {
        byte.is_ascii_digit().then(|| value * 10 + u32::from(byte - b'0'))
    })
}

impl fmt::Display for CalendarDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.iso8601())
    }
}

impl FromStr for CalendarDate {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_iso8601(s).ok_or(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_iso8601() {
        let date = CalendarDate::new(2026, 9, 9);
        assert_eq!(date.iso8601(), "2026-09-09");
        assert_eq!(CalendarDate::parse_iso8601("2026-09-09"), Some(date));
    }

    #[test]
    fn rejects_loose_spellings() {
        for text in ["2026-9-9", "2026-13-01", "2026-01-00", "x026-01-01", "2026-01-011"] {
            assert_eq!(CalendarDate::parse_iso8601(text), None, "{text}");
        }
    }

    #[test]
    fn orders_chronologically() {
        assert!(CalendarDate::new(2025, 12, 31) < CalendarDate::new(2026, 1, 1));
        assert!(CalendarDate::new(2026, 1, 2) > CalendarDate::new(2026, 1, 1));
    }
}
