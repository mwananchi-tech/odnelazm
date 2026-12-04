use chrono::{NaiveDate, NaiveTime};
use serde::{Deserialize, Serialize};

pub use crate::types::House;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HansardListing {
    pub house: House,
    pub date: NaiveDate,
    pub session_type: String,
    pub url: String,
    pub title: String,
    pub kind: HansardListingKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HansardListingKind {
    Transcript,
    ExternalPdf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HansardSitting {
    pub house: House,
    pub date: NaiveDate,
    pub day_of_week: String,
    pub session_type: String,
    pub time: Option<NaiveTime>,
    pub summary: Option<String>,
    pub sentiment: Option<String>,
    pub pdf_url: Option<String>,
    pub sections: Vec<HansardSection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HansardSubsection {
    pub title: String,
    pub contributions: Vec<Contribution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HansardSection {
    pub section_type: String,
    pub subsections: Vec<HansardSubsection>,
    pub contributions: Vec<Contribution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contribution {
    pub speaker_name: String,
    pub speaker_url: Option<String>,
    pub content: String,
    pub procedural_notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub name: String,
    pub url: String,
    pub house: House,
    pub role: Option<String>,
    pub constituency: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bill {
    pub name: String,
    pub year: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoteRecord {
    pub date: String,
    pub title: String,
    pub url: Option<String>,
    pub decision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParliamentaryActivity {
    pub date: String,
    pub topic: String,
    pub contribution_type: String,
    pub section_title: String,
    pub sitting_url: String,
    pub text_preview: String,
    pub url: String,
}

/// Why a member's service in the current Parliament ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StandingEnd {
    /// Died in office.
    Deceased,
    /// Stepped down, usually to take an executive appointment.
    Resigned,
    /// Removed by a recall petition under Article 104. No 13th Parliament
    /// member has been recalled; the variant is here so the mapping is
    /// ready if one ever is.
    Recalled,
    /// Left for a reason mzalendo does not record.
    TermEnded,
}

impl StandingEnd {
    /// Stable snake_case label used in the database and the API.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deceased => "deceased",
            Self::Resigned => "resigned",
            Self::Recalled => "recalled",
            Self::TermEnded => "term_ended",
        }
    }
}

/// Where a bill stands, bucketed for filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BillStageKind {
    /// Signed into law by the President.
    Law,
    /// Passed by the House and awaiting assent.
    Passed,
    /// Withdrawn, lapsed, or rejected.
    Stopped,
    /// Anywhere from First Reading to Presidential Assent.
    InProgress,
    /// The tracker has no stage for it.
    Unrecorded,
}

impl BillStageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Law => "law",
            Self::Passed => "passed",
            Self::Stopped => "stopped",
            Self::InProgress => "in_progress",
            Self::Unrecorded => "unrecorded",
        }
    }
}

/// One step in a bill's legislative journey, as the tracker shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillStage {
    pub label: String,
    /// Day-level only; the tracker states months or years for some stages.
    pub date: Option<NaiveDate>,
}

/// A bill as mzalendo's bill tracker records it: identity plus where it
/// stands today.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillTrackerEntry {
    pub tracker_url: String,
    pub name: String,
    pub year: Option<i32>,
    pub house: Option<String>,
    pub bill_number: Option<String>,
    pub parliament: Option<String>,
    /// Raw stage label: "Signed into law", "Passed", "Second Reading", ...
    pub stage: Option<String>,
    pub stage_kind: BillStageKind,
    /// Date the current stage was reached, when the page gives a day.
    pub stage_date: Option<NaiveDate>,
    /// Stages the bill has been through, oldest first.
    pub history: Vec<BillStage>,
    /// The parliament.go.ke file this record was read from, when the page
    /// names one.
    pub document: Option<BillDocument>,
}

/// A document on parliament.go.ke that mzalendo links a bill to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillDocument {
    pub url: String,
    pub kind: BillDocumentKind,
}

/// Which document the link points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BillDocumentKind {
    /// The bill's own text, which is what most tracker records link to.
    Bill,
    /// The Bills Tracker PDF, which lists a bill's progress rather than its
    /// text. Mzalendo links this for bills it has no checked copy of.
    Tracker,
}

impl BillDocumentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bill => "bill",
            Self::Tracker => "tracker",
        }
    }
}

/// One page of the bill tracker listing. `last_page` comes from the
/// pagination links so a caller can walk the whole tracker without guessing
/// at the end, which the site answers with a 404.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BillTrackerPage {
    pub entries: Vec<BillTrackerEntry>,
    pub last_page: u32,
}

// TODO: verify validity of counts to actual length of parsed data
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberProfile {
    pub name: String,
    pub slug: String,
    pub photo_url: Option<String>,
    pub biography: Option<String>,
    pub position_type: Option<String>,
    pub positions: Vec<String>,
    pub party: Option<String>,
    /// The member's county, from the profile page's County fact. Present
    /// for constituency MPs; senators and women reps represent a county
    /// directly, so theirs comes from the listing string at import time.
    pub county: Option<String>,
    /// How the member entered the House: Elected or Nominated.
    pub status: Option<String>,
    /// Why the member's service in this Parliament ended, when it has. The
    /// profile's note banner is the only place mzalendo records exits.
    pub standing_end: Option<StandingEnd>,
    /// The date mzalendo gives for the end of service.
    pub standing_ended_on: Option<NaiveDate>,
    /// The note sentence verbatim, kept for audit.
    pub standing_note: Option<String>,
    /// Citation mzalendo links for the exit (usually an official notice).
    pub standing_source_url: Option<String>,
    pub committees: Vec<String>,
    pub speeches_last_year: Option<u32>,
    pub speeches_total: Option<u32>,
    pub bills: Vec<Bill>,
    pub bills_total: Option<u32>,
    pub bills_pages: u32,
    pub voting_patterns: Vec<VoteRecord>,
    pub activity: Vec<ParliamentaryActivity>,
    pub activity_pages: u32,
}
