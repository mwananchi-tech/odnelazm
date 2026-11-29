//! Shared date-parsing helpers for source transcripts.
//!
//! Both the current PDF parser and the YouTube stream matcher face the
//! same problem: human-written English dates ("FEBRUARY 18, 2026",
//! "18th February 2026") whose weekday label must agree with the parsed
//! calendar date. The logic lives here so there is exactly one copy.

use chrono::{Datelike, NaiveDate};

/// Map an English month name (any case) to its number, 1–12.
pub fn month_number(name: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        "january" => 1,
        "february" => 2,
        "march" => 3,
        "april" => 4,
        "may" => 5,
        "june" => 6,
        "july" => 7,
        "august" => 8,
        "september" => 9,
        "october" => 10,
        "november" => 11,
        "december" => 12,
        _ => return None,
    })
}

/// True when `weekday` (an English weekday name, any case) is the day of
/// the week `date` actually falls on.
pub fn weekday_matches(date: NaiveDate, weekday: &str) -> bool {
    let actual = match date.weekday() {
        chrono::Weekday::Mon => "monday",
        chrono::Weekday::Tue => "tuesday",
        chrono::Weekday::Wed => "wednesday",
        chrono::Weekday::Thu => "thursday",
        chrono::Weekday::Fri => "friday",
        chrono::Weekday::Sat => "saturday",
        chrono::Weekday::Sun => "sunday",
    };
    weekday.eq_ignore_ascii_case(actual)
}
