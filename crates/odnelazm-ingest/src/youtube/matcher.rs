//! Matches archived stream titles to ingested sittings.
//!
//! The channel uses two title formats, with flexible whitespace and the
//! occasional typo:
//!
//! - National Assembly: `THE NATIONAL ASSEMBLY PROCEEDING WEDNESDAY,
//!   FEBRUARY 18, 2026 MORNING` (month before day)
//! - Senate: `The Senate Plenary || Wednesday 18th February 2026||
//!   Morning Session` (day, optionally ordinal, before month)
//!
//! Anything else — retreats, CPST courses, funerals, special sessions —
//! does not match. The weekday named in the title must agree with the
//! parsed date, mirroring the PDF parser's date validation.

use std::collections::HashMap;
use std::sync::LazyLock;

use chrono::NaiveDate;
use odnelazm::dates::{month_number, weekday_matches};
use regex::Regex;

use super::ArchivedStream;

/// The matching key for a sitting: how `sittings.house` and
/// `sittings.session_type` store their values.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SittingKey {
    pub house: &'static str,
    pub date: NaiveDate,
    pub session_type: &'static str,
}

static NA_HOUSE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)NATIONAL\s+ASSEMBLY\s+PROCEEDINGS?").unwrap());
static SENATE_HOUSE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)SENATE\s+PLENARY").unwrap());
static MONTH_DAY_YEAR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(January|February|March|April|May|June|July|August|September|October|November|December)\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+(\d{4})\b",
    )
    .unwrap()
});
static DAY_MONTH_YEAR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(\d{1,2})(?:st|nd|rd|th)?\s+(January|February|March|April|May|June|July|August|September|October|November|December),?\s+(\d{4})\b",
    )
    .unwrap()
});
static WEEKDAY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday)\b").unwrap()
});
static MORNING_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bMORNING\b").unwrap());
static AFTERNOON_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bAFTERNOON\b").unwrap());

/// Parse a title into a sitting key. Returns `None` for titles that do not
/// name a sitting (noise), lack a parseable date, name a weekday that
/// disagrees with the date, or carry no morning/afternoon marker.
pub fn match_sitting(title: &str) -> Option<SittingKey> {
    let house = if NA_HOUSE_RE.is_match(title) {
        "National Assembly"
    } else if SENATE_HOUSE_RE.is_match(title) {
        "Senate"
    } else {
        return None;
    };

    // Either date order: "FEBRUARY 18, 2026" or "18th February 2026".
    let date = MONTH_DAY_YEAR_RE
        .captures(title)
        .and_then(|c| {
            let month = month_number(&c[1])?;
            NaiveDate::from_ymd_opt(c[3].parse().ok()?, month, c[2].parse().ok()?)
        })
        .or_else(|| {
            DAY_MONTH_YEAR_RE.captures(title).and_then(|c| {
                let month = month_number(&c[2])?;
                NaiveDate::from_ymd_opt(c[3].parse().ok()?, month, c[1].parse().ok()?)
            })
        })?;

    // The sitting formats always name the weekday; require it and require
    // it to agree with the date.
    let weekday = WEEKDAY_RE.captures(title)?.get(1)?.as_str().to_owned();
    if !weekday_matches(date, &weekday) {
        return None;
    }

    let session_type = if MORNING_RE.is_match(title) {
        "Morning Sitting"
    } else if AFTERNOON_RE.is_match(title) {
        "Afternoon Sitting"
    } else {
        return None;
    };

    Some(SittingKey {
        house,
        date,
        session_type,
    })
}

impl SittingKey {
    /// Build a key from stored `sittings` row values. `None` when the house
    /// or session type does not map onto a streamed sitting (archive-era
    /// rows, sessions without a morning/afternoon marker). A source label
    /// suffix ("Afternoon Sitting · Mzalendo") is tolerated — some stored
    /// rows predate the canonicalisation at the parser.
    pub fn from_row(house: &str, date: NaiveDate, session_type: &str) -> Option<Self> {
        let house = match house {
            "National Assembly" => "National Assembly",
            "Senate" => "Senate",
            _ => return None,
        };
        let session_type = session_type.split('·').next().unwrap_or_default().trim();
        let session_type = match session_type {
            "Morning Sitting" => "Morning Sitting",
            "Afternoon Sitting" => "Afternoon Sitting",
            _ => return None,
        };
        Some(Self {
            house,
            date,
            session_type,
        })
    }
}

/// Index streams by sitting key. When several streams match one sitting
/// (the full proceeding plus a speaker-only camera, for example), the
/// longest stream wins — it is the one worth embedding.
pub fn index_streams(streams: &[ArchivedStream]) -> HashMap<SittingKey, ArchivedStream> {
    let mut index: HashMap<SittingKey, ArchivedStream> = HashMap::new();
    for stream in streams {
        let Some(key) = match_sitting(&stream.title) else {
            continue;
        };
        match index.get(&key) {
            Some(existing) if existing.duration_secs >= stream.duration_secs => {}
            _ => {
                index.insert(key, stream.clone());
            }
        }
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archived(title: &str, duration_secs: u64) -> ArchivedStream {
        ArchivedStream {
            video_id: format!("vid-{duration_secs}"),
            title: title.to_owned(),
            duration_secs,
        }
    }

    #[test]
    fn matches_both_house_title_formats() {
        let na =
            match_sitting("THE NATIONAL ASSEMBLY PROCEEDING WEDNESDAY,  FEBRUARY 18, 2026 MORNING")
                .unwrap();
        assert_eq!(na.house, "National Assembly");
        assert_eq!(na.date.to_string(), "2026-02-18");
        assert_eq!(na.session_type, "Morning Sitting");

        let senate =
            match_sitting("The Senate Plenary || Wednesday 18th February 2026|| Morning Session")
                .unwrap();
        assert_eq!(senate.house, "Senate");
        assert_eq!(senate.date.to_string(), "2026-02-18");
        assert_eq!(senate.session_type, "Morning Sitting");

        let afternoon =
            match_sitting("THE NATIONAL ASSEMBLY PROCEEDING TUESDAY,  FEBRUARY 17, 2026 AFTERNOON")
                .unwrap();
        assert_eq!(afternoon.session_type, "Afternoon Sitting");
        assert_eq!(afternoon.date.to_string(), "2026-02-17");
    }

    #[test]
    fn matches_current_channel_title_formats() {
        // The channel moved to ordinal dates, pluralised "PROCEEDINGS," and
        // comma-delimited Senate titles in late 2026; these are verbatim
        // titles from the live page.
        let na = match_sitting(
            "THE NATIONAL ASSEMBLY PROCEEDINGS, THURSDAY,  NOVEMBER 26TH,  2026,  AFTERNOON.",
        )
        .unwrap();
        assert_eq!(na.house, "National Assembly");
        assert_eq!(na.date.to_string(), "2026-11-26");
        assert_eq!(na.session_type, "Afternoon Sitting");

        let senate =
            match_sitting("The Senate Plenary, Thursday  26th November 2026. Afternoon Session")
                .unwrap();
        assert_eq!(senate.house, "Senate");
        assert_eq!(senate.date.to_string(), "2026-11-26");
        assert_eq!(senate.session_type, "Afternoon Sitting");
    }

    #[test]
    fn rejects_noise_titles() {
        for noise in [
            "2026 LEGISLATIVE RETREAT : STATE OF THE ECONOMY - (29TH JAN 2026)",
            "THE CPST MANDATORY COURSE III: LEGISLATIVE SUPERVISORY COURSE (5 FEB 2026)",
            "Final Journey Of Hon. Joseph Denar Hamisi, MP.",
            "REQUIEM MASS FOR THE LATE HON. DENAR JOSEPH HAMISI",
            "CPST GRADUATION CEREMONY GEWE  PROGRAME",
        ] {
            assert!(
                match_sitting(noise).is_none(),
                "noise title should not match: {noise}"
            );
        }
    }

    #[test]
    fn rejects_weekday_date_disagreement_and_missing_session() {
        // 18 February 2026 is a Wednesday, not a Thursday.
        assert!(
            match_sitting("THE NATIONAL ASSEMBLY PROCEEDING THURSDAY,  FEBRUARY 18, 2026 MORNING")
                .is_none()
        );

        // No morning/afternoon marker.
        assert!(
            match_sitting("THE NATIONAL ASSEMBLY PROCEEDING WEDNESDAY,  FEBRUARY 18, 2026")
                .is_none()
        );
    }

    #[test]
    fn keeps_the_channel_year_typos_that_are_self_consistent() {
        // The channel typo'd this 2026-era batch as 2025 — but 11 February
        // 2025 really was a Tuesday, so it parses and can match a sitting
        // from that date.
        let typo =
            match_sitting("THE NATIONAL ASSEMBLY PROCEEDING TUESDAY,  FEBRUARY 11, 2025 MORNING")
                .unwrap();
        assert_eq!(typo.date.to_string(), "2025-02-11");
    }

    #[test]
    fn from_row_tolerates_the_source_label_suffix() {
        let date = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        let plain = SittingKey::from_row("National Assembly", date, "Afternoon Sitting").unwrap();
        assert_eq!(plain.session_type, "Afternoon Sitting");

        let suffixed =
            SittingKey::from_row("Senate", date, "Afternoon Sitting · Mzalendo").unwrap();
        assert_eq!(suffixed.house, "Senate");
        assert_eq!(suffixed.session_type, "Afternoon Sitting");

        assert!(SittingKey::from_row("National Assembly", date, "Sitting").is_none());
        assert!(SittingKey::from_row("The House", date, "Morning Sitting").is_none());
    }

    #[test]
    fn index_prefers_the_longest_stream_for_duplicate_sittings() {
        // Real example from the channel: the full proceeding and a
        // speaker-only camera for the same sitting.
        let streams = vec![
            archived(
                "THE NATIONAL ASSEMBLY PROCEEDING THURSDAY,  FEBRUARY 12, 2026 AFTERNOON",
                4 * 3600 + 31 * 60,
            ),
            archived(
                "THE NATIONAL ASSEMBLY PROCEEDING THURSDAY,  FEBRUARY 12, 2026 AFTERNOON | SPEAKER",
                3 * 3600 + 43 * 60,
            ),
        ];
        let index = index_streams(&streams);
        assert_eq!(index.len(), 1);
        let best = index.values().next().unwrap();
        assert_eq!(best.duration_secs, 4 * 3600 + 31 * 60);
    }
}
