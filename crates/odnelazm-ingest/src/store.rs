use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use uuid::Uuid;

use odnelazm::{DataSource, HansardSitting, StandingEnd};

use crate::Result;
use crate::bill_match::BillIdentity;
use crate::bill_name::{BillNamePlan, BillNamingState};
use crate::extract::{ExtractedBillMention, ExtractedTopic};
use crate::news::{MatchTerms, NewsArticle, NewsSubject};
use crate::youtube::{SectionAnchor, TranscriptSegment};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestionRunStatus {
    Succeeded,
    Partial,
    Failed,
}

impl IngestionRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Partial => "partial",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct IngestionRunCompletion {
    pub status: IngestionRunStatus,
    pub discovered: u64,
    pub processed: u64,
    pub succeeded: u64,
    pub skipped: u64,
    pub failed: u64,
    pub error_message: Option<String>,
    pub error_metadata: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SittingReconciliation {
    pub sitting_id: Uuid,
    pub speakers_linked: u64,
}

impl IngestionRunCompletion {
    pub fn validate(&self) -> Result<()> {
        let outcomes = self
            .succeeded
            .checked_add(self.skipped)
            .and_then(|count| count.checked_add(self.failed));
        if outcomes != Some(self.processed) || self.processed > self.discovered {
            return Err(crate::IngestError::Store(format!(
                "invalid ingestion run counts: discovered={} processed={} succeeded={} skipped={} failed={}",
                self.discovered, self.processed, self.succeeded, self.skipped, self.failed
            )));
        }
        if self.status == IngestionRunStatus::Succeeded
            && (self.failed != 0 || self.error_message.is_some())
        {
            return Err(crate::IngestError::Store(
                "succeeded ingestion run cannot contain failures".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SittingSourceIdentity {
    pub source_key: String,
    pub source_url: String,
    pub normalized_url: String,
    pub external_key: Option<String>,
}

impl SittingSourceIdentity {
    pub fn from_sitting(sitting: &HansardSitting) -> Self {
        Self::from_observation(sitting.source, &sitting.url)
    }

    pub fn from_observation(source: DataSource, source_url: &str) -> Self {
        let source_key = match source {
            DataSource::Current => "mzalendo-current",
            DataSource::Archive => "mzalendo-archive",
        };
        let base_url = match source {
            DataSource::Current => "https://mzalendo.com",
            DataSource::Archive => "https://info.mzalendo.com",
        };
        let absolute_url =
            if source_url.starts_with("http://") || source_url.starts_with("https://") {
                source_url.to_owned()
            } else {
                format!("{base_url}/{}", source_url.trim_start_matches('/'))
            };
        let normalized_url = normalize_source_url(&absolute_url);
        let external_key = match source {
            DataSource::Current => current_external_key(&normalized_url),
            DataSource::Archive => None,
        };

        Self {
            source_key: source_key.to_owned(),
            source_url: absolute_url,
            normalized_url,
            external_key,
        }
    }
}

fn normalize_source_url(url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return url.trim_end_matches('/').to_owned();
    };
    if matches!(parsed.host_str(), Some("mzalendo.com" | "www.mzalendo.com")) {
        let _ = parsed.set_host(Some("mzalendo.com"));
        let _ = parsed.set_scheme("https");
    } else if matches!(
        parsed.host_str(),
        Some("info.mzalendo.com" | "www.info.mzalendo.com")
    ) {
        let _ = parsed.set_host(Some("info.mzalendo.com"));
        let _ = parsed.set_scheme("https");
    }
    parsed.set_query(None);
    parsed.set_fragment(None);
    let path = parsed.path().trim_end_matches('/').to_owned();
    parsed.set_path(if path.is_empty() { "/" } else { &path });
    parsed.to_string().trim_end_matches('/').to_owned()
}

fn current_external_key(normalized_url: &str) -> Option<String> {
    let parsed = url::Url::parse(normalized_url).ok()?;
    let segments: Vec<_> = parsed
        .path_segments()?
        .filter(|part| !part.is_empty())
        .collect();

    if let ["democracy-tools", "hansard", "document", id] = segments.as_slice()
        && id.chars().all(|c| c.is_ascii_digit())
    {
        return Some((*id).to_owned());
    }

    if let ["democracy-tools", "hansard", slug] = segments.as_slice()
        && let Some((_, id)) = slug.rsplit_once('-')
        && id.chars().all(|c| c.is_ascii_digit())
    {
        return Some(id.to_owned());
    }

    None
}

#[derive(Debug, Clone)]
pub struct SpeakerRecord {
    pub name: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BillRecord {
    pub name: String,
    pub bill_number: Option<String>,
    pub year: Option<i32>,
    pub sponsor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MemberRecord {
    pub name: String,
    pub url: String,
    pub source: DataSource,
    pub house: String,
    pub parliament: String,
    pub role: Option<String>,
    pub constituency: Option<String>,
    /// The member's county, derived from the listing constituency string
    /// for senators and women reps ("Senator for Nairobi county" →
    /// "Nairobi"); None for constituency MPs, whose county comes from the
    /// profile import instead.
    pub county: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberSourceIdentity {
    pub source_key: String,
    pub source_url: String,
    pub normalized_url: String,
    pub external_key: Option<String>,
}

impl MemberSourceIdentity {
    pub fn from_member(member: &MemberRecord) -> Self {
        Self::from_observation(member.source, &member.url)
    }

    pub fn from_observation(source: DataSource, source_url: &str) -> Self {
        let (source_key, base_url) = match source {
            DataSource::Current => ("mzalendo-current", "https://mzalendo.com"),
            DataSource::Archive => ("mzalendo-archive", "https://info.mzalendo.com"),
        };
        let source_url = source_url.trim();
        let absolute_url =
            if source_url.starts_with("http://") || source_url.starts_with("https://") {
                source_url.to_owned()
            } else {
                format!("{base_url}/{}", source_url.trim_start_matches('/'))
            };
        let normalized_url = normalize_source_url(&absolute_url);
        let external_key = member_external_key(&normalized_url);

        Self {
            source_key: source_key.to_owned(),
            source_url: absolute_url,
            normalized_url,
            external_key,
        }
    }
}

pub(crate) fn normalize_member_name(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn member_external_key(normalized_url: &str) -> Option<String> {
    let parsed = url::Url::parse(normalized_url).ok()?;
    let segments: Vec<_> = parsed
        .path_segments()?
        .filter(|part| !part.is_empty())
        .collect();

    match segments.as_slice() {
        ["person", slug] | ["mps-performance", _, _, slug] if !slug.is_empty() => {
            Some((*slug).to_owned())
        }
        _ => None,
    }
}

/// Profile data fetched from a member's individual profile page.
#[derive(Debug, Clone)]
pub struct MemberProfileData {
    pub photo_url: Option<String>,
    pub biography: Option<String>,
    pub party: Option<String>,
    /// The County fact from the profile page, present for constituency MPs.
    pub county: Option<String>,
    /// How the member entered: Elected or Nominated.
    pub status: Option<String>,
    /// Why service ended, when it has (deceased, resigned, recalled, ...).
    pub standing_end: Option<StandingEnd>,
    pub standing_ended_on: Option<NaiveDate>,
    pub standing_note: Option<String>,
    pub standing_source_url: Option<String>,
    pub positions: Vec<String>,
    pub committees: Vec<String>,
    pub speeches_last_year: Option<u32>,
    pub speeches_total: Option<u32>,
    pub bills_total: Option<u32>,
}

impl From<odnelazm::MemberProfile> for MemberProfileData {
    fn from(p: odnelazm::MemberProfile) -> Self {
        Self {
            photo_url: p.photo_url.map(|url| {
                if url.starts_with("http") {
                    url
                } else {
                    format!("https://mzalendo.com{url}")
                }
            }),
            biography: p.biography,
            party: p.party,
            county: p.county,
            status: p.status,
            standing_end: p.standing_end,
            standing_ended_on: p.standing_ended_on,
            standing_note: p.standing_note,
            standing_source_url: p.standing_source_url,
            positions: p.positions,
            committees: p.committees,
            speeches_last_year: p.speeches_last_year,
            speeches_total: p.speeches_total,
            bills_total: p.bills_total,
        }
    }
}

/// Derive the county from a listing constituency string for members who
/// represent a whole county: senators ("Senator for Nairobi county") and
/// women reps ("Woman Representative for Uasin Gishu"). Leaders' strings
/// carry a role prefix separated by "·" ("Deputy Speaker · Meru county"),
/// so each segment is tried. Returns None for constituency MPs
/// ("MP for Banissa constituency").
pub fn county_from_constituency(constituency: &str) -> Option<String> {
    constituency.split('·').find_map(county_from_segment)
}

fn county_from_segment(segment: &str) -> Option<String> {
    let trimmed = segment.trim();
    let upper = trimmed.to_uppercase();

    // "Senator for Nairobi county" / "Meru county"
    if upper.ends_with("COUNTY") {
        let before = trimmed
            .strip_suffix("county")
            .or_else(|| trimmed.strip_suffix("County"))?
            .trim();
        // Drop the role prefix, keeping multi-word counties intact:
        // "Senator for Homa Bay" → "Homa Bay"; a bare "Meru" has no prefix.
        let county = before
            .rsplit_once(" for ")
            .map(|(_, c)| c.trim())
            .unwrap_or(before);
        return (!county.is_empty()).then(|| {
            // Normalise "meru" back to title case the way the profile
            // pages spell it: first letter uppercase, rest as-is.
            let mut chars = county.chars();
            match chars.next() {
                None => county.to_owned(),
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            }
        });
    }

    // "Woman Representative for Nairobi" / "Woman Rep for Migori"
    if upper.starts_with("WOMAN RE") {
        return trimmed
            .split_once(" for ")
            .map(|(_, county)| county.trim())
            .filter(|county| !county.is_empty())
            .map(str::to_owned);
    }

    None
}

/// A (bill_mention, speaker) pair that has contribution text but no summary yet.
#[derive(Debug)]
pub struct PendingBillSummary {
    pub bill_mention_id: Uuid,
    pub speaker_id: Uuid,
    pub member_name: Option<String>,
    pub bill_name: String,
    pub date: NaiveDate,
    pub house: String,
    pub stage: Option<String>,
    pub contributions_text: String,
}

/// A (topic, speaker) pair that has contribution text but no summary yet.
#[derive(Debug)]
pub struct PendingTopicSummary {
    pub topic_id: Uuid,
    pub speaker_id: Uuid,
    pub member_name: Option<String>,
    pub topic_title: String,
    pub section_type: String,
    pub date: NaiveDate,
    pub house: String,
    pub contributions_text: String,
}

/// A topic row needing a topic-level summary across all contributors.
/// Carries the full sitting transcript as JSON for context.
#[derive(Debug)]
pub struct PendingTopicAppearanceSummary {
    pub topic_id: Uuid,
    pub title: String,
    pub section_type: String,
    pub date: NaiveDate,
    pub house: String,
    pub session_type: String,
    pub sitting_raw_json: serde_json::Value,
}

/// A bill_mention row needing a node-level summary.
/// Carries the full sitting transcript as JSON for context.
#[derive(Debug)]
pub struct PendingBillAppearanceSummary {
    pub bill_mention_id: Uuid,
    pub bill_name: String,
    pub bill_number: Option<String>,
    pub stage: Option<String>,
    pub section_title: String,
    pub date: NaiveDate,
    pub house: String,
    pub session_type: String,
    pub sitting_raw_json: serde_json::Value,
}

/// One sitting's context for assembling a bill's full journey summary.
#[derive(Debug, serde::Deserialize)]
pub struct BillMentionContext {
    pub date: NaiveDate,
    pub house: String,
    pub stage: Option<String>,
    pub section_title: String,
    pub summary: Option<String>,
    pub speakers_text: Option<String>,
}

/// A bill row needing a full journey summary.
#[derive(Debug)]
pub struct PendingBillJourneySummary {
    pub bill_id: Uuid,
    pub bill_name: String,
    pub bill_number: Option<String>,
    pub year: Option<i32>,
    pub sponsor: Option<String>,
    pub mentions: Vec<BillMentionContext>,
}

/// A sitting row needing a rich AI-generated summary.
#[derive(Debug)]
pub struct PendingSittingSummary {
    pub sitting_id: Uuid,
    pub date: NaiveDate,
    pub house: String,
    pub session_type: String,
    pub existing_summary: Option<String>,
    pub raw_json: serde_json::Value,
}

/// A sitting row needing a YouTube stream link, transcript, and/or section
/// alignment, newest first. `raw_json` is the sitting's full payload; the
/// aligner reads its official sections from here.
#[derive(Debug)]
pub struct PendingSittingYoutube {
    pub sitting_id: Uuid,
    pub date: NaiveDate,
    pub house: String,
    pub session_type: String,
    pub raw_json: serde_json::Value,
    /// True when the stream link is still missing: the sitting needs
    /// candidate matching, the timestamp gate, and a transcript fetch.
    pub needs_link: bool,
    /// True when the transcript text is still missing (implies the link
    /// landed but captions have not been fetched).
    pub needs_transcript: bool,
    /// The stored stream URL when a link already landed, used to fetch the
    /// transcript without re-running the matcher.
    pub youtube_url: Option<String>,
}

#[async_trait]
pub trait DataStore: Send + Sync {
    async fn migrate(&self) -> Result<()>;

    async fn start_ingestion_run(
        &self,
        source_key: &str,
        metadata: serde_json::Value,
    ) -> Result<Uuid>;
    async fn finish_ingestion_run(
        &self,
        run_id: Uuid,
        completion: &IngestionRunCompletion,
    ) -> Result<()>;

    /// Atomically replace all sitting-scoped derived projections with one
    /// extraction snapshot. Missing rows are retained but marked inactive.
    async fn reconcile_sitting(
        &self,
        sitting: &HansardSitting,
        parliament: &str,
        speakers: &[(SpeakerRecord, u32)],
        bill_mentions: &[ExtractedBillMention],
        topics: &[ExtractedTopic],
    ) -> Result<SittingReconciliation>;
    async fn list_ingested_sitting_sources(&self) -> Result<Vec<SittingSourceIdentity>>;
    async fn store_sitting_embedding(&self, sitting_id: Uuid, embedding: Vec<f32>) -> Result<()>;

    async fn upsert_member(&self, member: &MemberRecord) -> Result<Uuid>;
    async fn link_speakers_to_members(&self, parliament: &str) -> Result<u64>;
    async fn link_bill_sponsors_to_members(&self) -> Result<u64>;

    /// Return all (id, url) pairs for stored members: used by the profile import pass.
    async fn list_member_urls(&self) -> Result<Vec<(Uuid, String)>>;

    /// Every member's profile URL, newest source first, regardless of whether
    /// they appeared in the latest roster. Standing checks need the members
    /// who already left the House, and the roster no longer lists them.
    async fn list_all_member_urls(&self) -> Result<Vec<(Uuid, String)>>;

    /// Identity of every stored bill: id, name, printed number, year. Bill
    /// matching happens in Rust over this list, so both sides of the
    /// comparison share one normalizer.
    async fn list_bill_identities(&self) -> Result<Vec<BillIdentity>>;

    /// Record a bill's tracker stage and journey. Fresh tracker data is
    /// truth, so these columns are replaced rather than coalesced.
    async fn store_bill_tracker(
        &self,
        bill_id: Uuid,
        entry: &odnelazm::BillTrackerEntry,
    ) -> Result<()>;

    /// Clear stage data on every bill the run did not refresh. Call this only
    /// after a complete walk of the tracker, so a failed crawl never wipes
    /// good data. Returns how many bills were cleared.
    async fn clear_stale_bill_stages(&self, keep: &[Uuid]) -> Result<u64>;

    /// Record the parliament.go.ke document a bill's tracker page links. A
    /// page with no document still records the check, so it is not refetched
    /// on every run.
    async fn store_bill_document(
        &self,
        bill_id: Uuid,
        document: Option<&odnelazm::BillDocument>,
    ) -> Result<()>;

    /// Bills whose tracker page we can read and whose document link is
    /// missing or older than `max_age_days`, oldest check first.
    async fn list_bills_needing_documents(&self, max_age_days: i64) -> Result<Vec<(Uuid, String)>>;

    /// Every bill with the fields the naming target reads: current name,
    /// printed number, year, earliest debate year, tracker link, debate count,
    /// and when the tracker page last named it.
    async fn list_bills_for_naming(&self) -> Result<Vec<BillNamingState>>;

    /// Apply a naming plan in one transaction: rename bills, then fold each
    /// duplicate into its survivor so no debate is lost. `checked` names the
    /// bills whose tracker page was read this run. Returns (renamed, merged).
    async fn apply_bill_names(&self, plan: &BillNamePlan, checked: &[Uuid]) -> Result<(u64, u64)>;

    /// Store stories read from news feeds. Stories already held are left as
    /// they are. Returns how many were new.
    async fn store_news_articles(&self, articles: &[NewsArticle]) -> Result<u64>;

    /// Bills debated in the last 90 days that have not been matched since
    /// the newest collected story. Most recently debated first.
    async fn pending_bill_news(&self, limit: u32) -> Result<Vec<NewsSubject>>;

    /// Statements and questions from the last 30 days that have a summary
    /// and have not been matched since the newest collected story. Newest
    /// first.
    async fn pending_topic_news(&self, limit: u32) -> Result<Vec<NewsSubject>>;

    /// Collected stories that match the subject's terms within its date
    /// window, were collected after its last match, and are not linked to it
    /// yet. Newest first.
    async fn news_candidates(
        &self,
        subject: &NewsSubject,
        terms: &MatchTerms,
        limit: u32,
    ) -> Result<Vec<NewsArticle>>;

    /// Link the kept stories (by URL) to the subject and record when it was
    /// matched, in one transaction. An empty list only records the match.
    async fn store_news_links(
        &self,
        subject: &NewsSubject,
        urls: &[String],
        model: &str,
        checked_at: DateTime<Utc>,
    ) -> Result<()>;

    /// Enrich an existing member row with profile-page data.
    async fn update_member_profile(
        &self,
        member_id: Uuid,
        enrichment: &MemberProfileData,
    ) -> Result<()>;

    /*  Enrichment */

    /// Return up to `limit` (bill_mention, speaker) pairs that have
    /// contributions_text but no summary yet.
    async fn pending_bill_summaries(&self, limit: u32) -> Result<Vec<PendingBillSummary>>;

    /// Persist an AI-generated summary for a bill mention speaker row.
    async fn store_bill_mention_summary(
        &self,
        bill_mention_id: Uuid,
        speaker_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()>;

    async fn pending_topic_summaries(&self, limit: u32) -> Result<Vec<PendingTopicSummary>>;

    async fn store_topic_summary(
        &self,
        topic_id: Uuid,
        speaker_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()>;

    async fn pending_topic_appearance_summaries(
        &self,
        limit: u32,
    ) -> Result<Vec<PendingTopicAppearanceSummary>>;

    async fn store_topic_appearance_summary(
        &self,
        topic_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()>;

    /* Bill node / journey / sitting enrichment */

    async fn pending_bill_appearance_summaries(
        &self,
        limit: u32,
    ) -> Result<Vec<PendingBillAppearanceSummary>>;
    async fn store_bill_appearance_summary(
        &self,
        bill_mention_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()>;

    async fn pending_bill_journey_summaries(
        &self,
        limit: u32,
    ) -> Result<Vec<PendingBillJourneySummary>>;
    async fn store_bill_journey_summary(
        &self,
        bill_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()>;

    async fn pending_sitting_summaries(&self, limit: u32) -> Result<Vec<PendingSittingSummary>>;
    async fn store_sitting_generated_summary(
        &self,
        sitting_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()>;

    /* YouTube enrichment */

    /// Sittings from the current source that still lack a YouTube stream
    /// link and/or transcript. Oldest-first exists so two runs can cover one
    /// backlog from both ends; it is a one-off backfill lever.
    async fn pending_sittings_without_youtube(
        &self,
        limit: u32,
        oldest_first: bool,
    ) -> Result<Vec<PendingSittingYoutube>>;

    /// Link a sitting to its archived stream, store the flattened transcript
    /// text when one was fetched, and replace the timestamped transcript
    /// segments wholesale — all in one transaction. Segments are a
    /// source-fetched cache, so a fresh fetch is truth.
    async fn store_sitting_youtube(
        &self,
        sitting_id: Uuid,
        youtube_url: &str,
        youtube_transcript: Option<&str>,
        transcript_segments: &[TranscriptSegment],
    ) -> Result<()>;

    /// Load a sitting's stored transcript segments, for alignment without
    /// re-fetching.
    async fn get_sitting_transcript_segments(
        &self,
        sitting_id: Uuid,
    ) -> Result<Vec<TranscriptSegment>>;

    /// Replace a sitting's per-section video timestamps — the alignment of
    /// its official sections against the caption timeline. Fresh is truth.
    async fn store_sitting_section_timestamps(
        &self,
        sitting_id: Uuid,
        anchors: &[SectionAnchor],
    ) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use odnelazm::DataSource;

    use super::{
        IngestionRunCompletion, IngestionRunStatus, MemberSourceIdentity, SittingSourceIdentity,
        county_from_constituency, normalize_member_name,
    };

    fn completion(status: IngestionRunStatus) -> IngestionRunCompletion {
        IngestionRunCompletion {
            status,
            discovered: 3,
            processed: 3,
            succeeded: 1,
            skipped: 1,
            failed: 1,
            error_message: Some("one failed".to_owned()),
            error_metadata: serde_json::json!({}),
        }
    }

    #[test]
    fn ingestion_run_counts_require_one_outcome_per_processed_item() {
        assert!(completion(IngestionRunStatus::Partial).validate().is_ok());
        let mut invalid = completion(IngestionRunStatus::Partial);
        invalid.processed = 2;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn succeeded_ingestion_run_rejects_failure_metadata() {
        assert!(
            completion(IngestionRunStatus::Succeeded)
                .validate()
                .is_err()
        );
    }

    #[test]
    fn current_old_slug_and_document_url_share_external_key() {
        let old = SittingSourceIdentity::from_observation(
            DataSource::Current,
            "https://mzalendo.com/democracy-tools/hansard/thursday-12th-february-2026-afternoon-sitting-2438/",
        );
        let redesigned = SittingSourceIdentity::from_observation(
            DataSource::Current,
            "/democracy-tools/hansard/document/2438/",
        );

        assert_eq!(old.external_key.as_deref(), Some("2438"));
        assert_eq!(old.external_key, redesigned.external_key);
        assert_eq!(redesigned.source_key, "mzalendo-current");
    }

    #[test]
    fn source_url_normalization_qualifies_paths_and_removes_non_identity_parts() {
        let identity = SittingSourceIdentity::from_observation(
            DataSource::Current,
            "/democracy-tools/hansard/document/3096/?download=1#transcript",
        );

        assert_eq!(
            identity.source_url,
            "https://mzalendo.com/democracy-tools/hansard/document/3096/?download=1#transcript"
        );
        assert_eq!(
            identity.normalized_url,
            "https://mzalendo.com/democracy-tools/hansard/document/3096"
        );
        assert_eq!(identity.external_key.as_deref(), Some("3096"));
    }

    #[test]
    fn archive_timestamp_is_not_an_external_key() {
        let identity = SittingSourceIdentity::from_observation(
            DataSource::Archive,
            "https://info.mzalendo.com/hansard/sitting/national_assembly/2025-07-01-14-30-00/",
        );

        assert_eq!(identity.source_key, "mzalendo-archive");
        assert_eq!(identity.external_key, None);
        assert_eq!(
            identity.normalized_url,
            "https://info.mzalendo.com/hansard/sitting/national_assembly/2025-07-01-14-30-00"
        );
    }

    #[test]
    fn unrelated_current_numeric_suffix_is_not_an_external_key() {
        let identity = SittingSourceIdentity::from_observation(
            DataSource::Current,
            "https://mzalendo.com/person/member-2438/",
        );

        assert_eq!(identity.external_key, None);
    }

    #[test]
    fn malformed_document_identifier_is_not_an_external_key() {
        for url in [
            "/democracy-tools/hansard/document/2438-extra/",
            "/democracy-tools/hansard/document/",
            "/democracy-tools/hansard/not-a-sitting/",
        ] {
            let identity = SittingSourceIdentity::from_observation(DataSource::Current, url);
            assert_eq!(identity.external_key, None, "unexpected key for {url}");
        }
    }

    #[test]
    fn current_member_relative_and_absolute_urls_share_identity() {
        let relative = MemberSourceIdentity::from_observation(
            DataSource::Current,
            "/mps-performance/national-assembly/13th-parliament/example-member/",
        );
        let absolute = MemberSourceIdentity::from_observation(
            DataSource::Current,
            "http://www.mzalendo.com/mps-performance/national-assembly/13th-parliament/example-member?tab=activity#top",
        );

        assert_eq!(relative.normalized_url, absolute.normalized_url);
        assert_eq!(relative.external_key.as_deref(), Some("example-member"));
        assert_eq!(relative.external_key, absolute.external_key);
        assert_eq!(relative.source_key, "mzalendo-current");
    }

    #[test]
    fn current_member_profile_routes_share_external_key() {
        let legacy =
            MemberSourceIdentity::from_observation(DataSource::Current, "/person/example-member/");
        let current = MemberSourceIdentity::from_observation(
            DataSource::Current,
            "/mps-performance/national-assembly/13th-parliament/example-member/",
        );

        assert_ne!(legacy.normalized_url, current.normalized_url);
        assert_eq!(legacy.external_key, current.external_key);
    }

    #[test]
    fn archive_member_relative_and_absolute_urls_share_identity() {
        let relative =
            MemberSourceIdentity::from_observation(DataSource::Archive, "/person/example-member/");
        let absolute = MemberSourceIdentity::from_observation(
            DataSource::Archive,
            "https://info.mzalendo.com/person/example-member/?ref=list",
        );

        assert_eq!(relative.normalized_url, absolute.normalized_url);
        assert_eq!(relative.external_key.as_deref(), Some("example-member"));
        assert_eq!(relative.source_key, "mzalendo-archive");
    }

    #[test]
    fn member_name_normalization_is_case_and_whitespace_insensitive() {
        assert_eq!(normalize_member_name("  Jane\n  W.  DOE "), "jane w. doe");
    }

    #[test]
    fn unrelated_member_url_has_no_external_key() {
        let identity = MemberSourceIdentity::from_observation(
            DataSource::Current,
            "/organizations/example-member/",
        );

        assert_eq!(identity.external_key, None);
    }

    #[test]
    fn county_derives_from_senator_and_woman_rep_strings() {
        assert_eq!(
            county_from_constituency("Senator for Nairobi county"),
            Some("Nairobi".to_owned())
        );
        assert_eq!(
            county_from_constituency("Deputy Speaker · Woman Representative for Uasin Gishu"),
            Some("Uasin Gishu".to_owned())
        );
        assert_eq!(
            county_from_constituency("Woman Representative for Migori"),
            Some("Migori".to_owned())
        );
        assert_eq!(
            county_from_constituency("Majority Leader · Kericho county"),
            Some("Kericho".to_owned())
        );
        assert_eq!(
            county_from_constituency("Senator for Homa Bay county"),
            Some("Homa Bay".to_owned())
        );
        assert_eq!(
            county_from_constituency("Senator for Tharaka Nithi county"),
            Some("Tharaka Nithi".to_owned())
        );
        assert_eq!(
            county_from_constituency("Senator for Elgeyo Marakwet county"),
            Some("Elgeyo Marakwet".to_owned())
        );
        assert_eq!(
            county_from_constituency("Meru county"),
            Some("Meru".to_owned())
        );
        assert_eq!(
            county_from_constituency("MP for Banissa constituency"),
            None
        );
        assert_eq!(
            county_from_constituency("MNA for Isiolo South constituency"),
            None
        );
    }
}
