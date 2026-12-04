use async_trait::async_trait;
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use msingi::HansardSitting;

use crate::{
    Result,
    bill_match::BillIdentity,
    bill_name::{BillNamePlan, BillNamingState},
    extract::{ExtractedBillMention, ExtractedTopic},
    news::{MatchTerms, NewsArticle, NewsSubject, NewsSubjectKind},
    store::{
        BillMentionContext, DataStore, IngestionRunCompletion, MemberProfileData, MemberRecord,
        MemberSourceIdentity, PendingBillAppearanceSummary, PendingBillJourneySummary,
        PendingBillSummary, PendingSittingSummary, PendingSittingYoutube,
        PendingTopicAppearanceSummary, PendingTopicSummary, SittingReconciliation,
        SittingSourceIdentity, SpeakerRecord, normalize_member_name,
    },
    youtube::{SectionAnchor, TranscriptSegment},
};

#[cfg(test)]
const SOURCE_IDENTITY_MIGRATION: &str =
    include_str!("../migrations/0015_source_identity_foundation.sql");
#[cfg(test)]
const DERIVED_RECONCILIATION_MIGRATION: &str =
    include_str!("../migrations/0016_derived_reconciliation.sql");
#[cfg(test)]
const INGESTION_RUN_ACCOUNTING_MIGRATION: &str =
    include_str!("../migrations/0017_ingestion_run_accounting.sql");
#[cfg(test)]
const SITTING_PARLIAMENT_MIGRATION: &str =
    include_str!("../migrations/0018_sitting_parliament.sql");
#[cfg(test)]
const SPEAKER_CONTEXT_MIGRATION: &str = include_str!("../migrations/0019_speaker_context.sql");
#[cfg(test)]
const SITTING_YOUTUBE_TRANSCRIPT_MIGRATION: &str =
    include_str!("../migrations/0020_sitting_youtube_transcript.sql");
#[cfg(test)]
const SITTING_TRANSCRIPT_SEGMENTS_MIGRATION: &str =
    include_str!("../migrations/0021_sitting_transcript_segments.sql");
#[cfg(test)]
const SITTING_SECTION_TIMESTAMPS_MIGRATION: &str =
    include_str!("../migrations/0022_sitting_section_timestamps.sql");
#[cfg(test)]
const MEMBER_COUNTY_MIGRATION: &str = include_str!("../migrations/0023_member_county.sql");
#[cfg(test)]
const MEMBER_STANDING_MIGRATION: &str = include_str!("../migrations/0024_member_standing.sql");
#[cfg(test)]
const BILL_STAGE_MIGRATION: &str = include_str!("../migrations/0025_bill_stage.sql");
#[cfg(test)]
const BILL_DOCUMENT_MIGRATION: &str = include_str!("../migrations/0026_bill_document.sql");
#[cfg(test)]
const BILL_NAME_MIGRATION: &str = include_str!("../migrations/0027_bill_name.sql");
#[cfg(test)]
const NEWS_MIGRATION: &str = include_str!("../migrations/0028_news.sql");

const MIGRATIONS: &str = concat!(
    include_str!("../migrations/0001_init.sql"),
    "\n",
    include_str!("../migrations/0002_bill_speakers.sql"),
    "\n",
    include_str!("../migrations/0004_members.sql"),
    "\n",
    include_str!("../migrations/0005_topics.sql"),
    "\n",
    include_str!("../migrations/0006_contribution_text.sql"),
    "\n",
    include_str!("../migrations/0007_member_enrichment.sql"),
    "\n",
    include_str!("../migrations/0008_fix_bill_mentions_unique.sql"),
    "\n",
    include_str!("../migrations/0009_bill_sponsor_id.sql"),
    "\n",
    include_str!("../migrations/0010_bill_summary.sql"),
    "\n",
    include_str!("../migrations/0011_sitting_youtube.sql"),
    "\n",
    include_str!("../migrations/0012_sitting_generated_summary.sql"),
    "\n",
    include_str!("../migrations/0013_summary_model.sql"),
    "\n",
    include_str!("../migrations/0014_topic_summary.sql"),
    "\n",
    include_str!("../migrations/0015_source_identity_foundation.sql"),
    "\n",
    include_str!("../migrations/0016_derived_reconciliation.sql"),
    "\n",
    include_str!("../migrations/0017_ingestion_run_accounting.sql"),
    "\n",
    include_str!("../migrations/0018_sitting_parliament.sql"),
    "\n",
    include_str!("../migrations/0019_speaker_context.sql"),
    "\n",
    include_str!("../migrations/0020_sitting_youtube_transcript.sql"),
    "\n",
    include_str!("../migrations/0021_sitting_transcript_segments.sql"),
    "\n",
    include_str!("../migrations/0022_sitting_section_timestamps.sql"),
    "\n",
    include_str!("../migrations/0023_member_county.sql"),
    "\n",
    include_str!("../migrations/0024_member_standing.sql"),
    "\n",
    include_str!("../migrations/0025_bill_stage.sql"),
    "\n",
    include_str!("../migrations/0026_bill_document.sql"),
    "\n",
    include_str!("../migrations/0027_bill_name.sql"),
    include_str!("../migrations/0028_news.sql"),
);

const UPDATE_SITTING_SQL: &str = r#"
    UPDATE sittings SET
        summary   = COALESCE($1, summary),
        sentiment = COALESCE($2, sentiment),
        pdf_url   = COALESCE($3, pdf_url),
        raw_json  = $4,
        parliament = COALESCE($5, parliament),
        generated_summary_stale_at = CASE
            WHEN generated_summary IS NOT NULL
             AND generated_summary_input_hash IS DISTINCT FROM md5($4::jsonb::text)
            THEN COALESCE(generated_summary_stale_at, now())
            ELSE generated_summary_stale_at
        END
    WHERE id = $6
"#;

const INSERT_SITTING_SQL: &str = r#"
    INSERT INTO sittings
        (id, url, house, date, session_type, source, summary, sentiment, pdf_url, raw_json, parliament)
    VALUES
        (uuid_generate_v4(), $1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
    ON CONFLICT (url) DO UPDATE SET
        summary   = COALESCE(EXCLUDED.summary, sittings.summary),
        sentiment = COALESCE(EXCLUDED.sentiment, sittings.sentiment),
        pdf_url   = COALESCE(EXCLUDED.pdf_url, sittings.pdf_url),
        raw_json  = EXCLUDED.raw_json,
        parliament = COALESCE(EXCLUDED.parliament, sittings.parliament),
        generated_summary_stale_at = CASE
            WHEN sittings.generated_summary IS NOT NULL
             AND sittings.generated_summary_input_hash IS DISTINCT FROM md5(EXCLUDED.raw_json::text)
            THEN COALESCE(sittings.generated_summary_stale_at, now())
            ELSE sittings.generated_summary_stale_at
        END
    RETURNING id
"#;

const FIND_MEMBER_SOURCE_BY_EXTERNAL_KEY_SQL: &str = r#"
    SELECT member_id, id
    FROM member_sources
    WHERE data_source_id = $1 AND external_key = $2
"#;

const FIND_MEMBER_SOURCE_BY_URL_SQL: &str = r#"
    SELECT member_id, id
    FROM member_sources
    WHERE data_source_id = $1 AND normalized_url = $2
"#;

const FIND_CANONICAL_MEMBER_SQL: &str = r#"
    SELECT id
    FROM members
    WHERE lower(regexp_replace(btrim(name), '\s+', ' ', 'g')) = $1
      AND house = $2
      AND parliament = $3
      AND constituency IS NOT DISTINCT FROM $4
    LIMIT 2
    FOR UPDATE
"#;

const UPDATE_CANONICAL_MEMBER_SQL: &str = r#"
    UPDATE members SET
        name         = $1,
        role         = COALESCE($2, role),
        constituency = COALESCE($3, constituency),
        county       = COALESCE($4, county)
    WHERE id = $5
"#;

const INSERT_MEMBER_SOURCE_SQL: &str = r#"
    INSERT INTO member_sources
        (member_id, data_source_id, external_key, source_url, normalized_url, raw_metadata)
    VALUES ($1, $2, $3, $4, $5, $6)
"#;

#[derive(Debug, Clone)]
pub struct PostgresStore {
    pool: PgPool,
}

impl PostgresStore {
    pub async fn connect(database_url: &str) -> Result<Self> {
        // persistent(false) on every query uses PostgreSQL's unnamed prepared statement slot,
        // which the server overwrites on each use rather than accumulating named statements
        // (sqlx_s_1, sqlx_s_2, ...) that persist across connection reuse by a pooler.
        // A small pool: the pipeline never runs more than a handful of queries
        // at once, and a session-mode pooler caps clients across every job
        // sharing the database.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(5)
            .connect(database_url)
            .await?;
        Ok(Self { pool })
    }

    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn upsert_sitting_in_tx(
        tx: &mut Transaction<'_, Postgres>,
        sitting: &HansardSitting,
        parliament: &str,
    ) -> Result<Uuid> {
        let raw_json = serde_json::to_value(sitting)?;
        let house = sitting.house.to_string();
        let source = sitting.source.to_string();
        let identity = SittingSourceIdentity::from_sitting(sitting);

        let (data_source_id,): (Uuid,) =
            sqlx::query_as("SELECT id FROM data_sources WHERE source_key = $1 FOR UPDATE")
                .persistent(false)
                .bind(&identity.source_key)
                .fetch_one(&mut **tx)
                .await?;

        let mut resolved: Option<(Uuid, Uuid)> = None;
        if let Some(external_key) = identity.external_key.as_deref() {
            resolved = sqlx::query_as(
                "SELECT sitting_id, id FROM sitting_sources WHERE data_source_id = $1 AND external_key = $2",
            )
            .persistent(false)
            .bind(data_source_id)
            .bind(external_key)
            .fetch_optional(&mut **tx)
            .await?;
        }
        if resolved.is_none() {
            resolved = sqlx::query_as(
                "SELECT sitting_id, id FROM sitting_sources WHERE data_source_id = $1 AND normalized_url = $2",
            )
            .persistent(false)
            .bind(data_source_id)
            .bind(&identity.normalized_url)
            .fetch_optional(&mut **tx)
            .await?;
        }

        let (sitting_id, sitting_source_id) = if let Some((sitting_id, source_id)) = resolved {
            sqlx::query(UPDATE_SITTING_SQL)
                .persistent(false)
                .bind(sitting.summary.as_deref())
                .bind(sitting.sentiment.as_deref())
                .bind(sitting.pdf_url.as_deref())
                .bind(&raw_json)
                .bind(parliament)
                .bind(sitting_id)
                .execute(&mut **tx)
                .await?;
            (sitting_id, Some(source_id))
        } else {
            let (sitting_id,): (Uuid,) = sqlx::query_as(INSERT_SITTING_SQL)
                .persistent(false)
                .bind(&identity.source_url)
                .bind(&house)
                .bind(sitting.date)
                .bind(&sitting.session_type)
                .bind(&source)
                .bind(sitting.summary.as_deref())
                .bind(sitting.sentiment.as_deref())
                .bind(sitting.pdf_url.as_deref())
                .bind(&raw_json)
                .bind(parliament)
                .fetch_one(&mut **tx)
                .await?;
            (sitting_id, None)
        };

        if let Some(source_id) = sitting_source_id {
            sqlx::query(
                r#"
                UPDATE sitting_sources SET
                    source_url = $1, normalized_url = $2,
                    external_key = COALESCE($3, external_key), last_seen_at = now()
                WHERE id = $4
                "#,
            )
            .persistent(false)
            .bind(&identity.source_url)
            .bind(&identity.normalized_url)
            .bind(identity.external_key.as_deref())
            .bind(source_id)
            .execute(&mut **tx)
            .await?;
        } else {
            sqlx::query(
                r#"
                INSERT INTO sitting_sources
                    (sitting_id, data_source_id, external_key, source_url, normalized_url)
                VALUES ($1, $2, $3, $4, $5)
                "#,
            )
            .persistent(false)
            .bind(sitting_id)
            .bind(data_source_id)
            .bind(identity.external_key.as_deref())
            .bind(&identity.source_url)
            .bind(&identity.normalized_url)
            .execute(&mut **tx)
            .await?;
        }

        Ok(sitting_id)
    }

    async fn link_sitting_speakers_in_tx(
        tx: &mut Transaction<'_, Postgres>,
        sitting_id: Uuid,
        source: msingi::DataSource,
    ) -> Result<u64> {
        let speakers: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
            r#"
            SELECT DISTINCT sp.id, sp.name, sp.url
            FROM speakers sp
            JOIN sitting_speakers ss ON ss.speaker_id = sp.id
            WHERE ss.sitting_id = $1 AND ss.active AND sp.member_id IS NULL
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .fetch_all(&mut **tx)
        .await?;

        let mut linked = 0;
        for (speaker_id, name, url) in speakers {
            let member_id = if let Some(url) = url {
                let identity = MemberSourceIdentity::from_observation(source, &url);
                let (data_source_id,): (Uuid,) =
                    sqlx::query_as("SELECT id FROM data_sources WHERE source_key = $1")
                        .persistent(false)
                        .bind(&identity.source_key)
                        .fetch_one(&mut **tx)
                        .await?;
                let candidates: Vec<(Uuid,)> = sqlx::query_as(
                    r#"
                    SELECT DISTINCT member_id
                    FROM member_sources
                    WHERE data_source_id = $1
                      AND (($2::TEXT IS NOT NULL AND external_key = $2)
                           OR normalized_url = $3)
                    LIMIT 2
                    "#,
                )
                .persistent(false)
                .bind(data_source_id)
                .bind(identity.external_key.as_deref())
                .bind(&identity.normalized_url)
                .fetch_all(&mut **tx)
                .await?;
                match candidates.as_slice() {
                    [(member_id,)] => Some(*member_id),
                    _ => None,
                }
            } else if name.len() > 5 {
                let candidates: Vec<(Uuid, f64)> = sqlx::query_as(
                    r#"
                    WITH cleaned AS (
                        SELECT clean_speaker_name($1) AS name
                    ), scored AS (
                        SELECT m.id,
                               greatest(
                                   word_similarity(c.name, m.name),
                                   similarity(c.name, m.name)
                               )::FLOAT AS score
                        FROM members m
                        CROSS JOIN cleaned c
                        JOIN sittings s ON s.id = $2
                                       AND s.house = m.house
                                       AND s.parliament = m.parliament
                    )
                    SELECT id, score
                    FROM scored
                    WHERE score >= 0.45
                    ORDER BY score DESC
                    LIMIT 2
                    "#,
                )
                .persistent(false)
                .bind(&name)
                .bind(sitting_id)
                .fetch_all(&mut **tx)
                .await?;
                match candidates.as_slice() {
                    [(member_id, _)] => Some(*member_id),
                    [(member_id, best), (_, second)] if best > second => Some(*member_id),
                    _ => None,
                }
            } else {
                None
            };

            if let Some(member_id) = member_id {
                linked += sqlx::query(
                    "UPDATE speakers SET member_id = $1 WHERE id = $2 AND member_id IS NULL",
                )
                .persistent(false)
                .bind(member_id)
                .bind(speaker_id)
                .execute(&mut **tx)
                .await?
                .rows_affected();
            }
        }

        Ok(linked)
    }

    async fn link_url_speakers_in_tx(tx: &mut Transaction<'_, Postgres>) -> Result<u64> {
        let observations: Vec<(Uuid, String, String)> = sqlx::query_as(
            r#"
            SELECT DISTINCT sp.id, ds.source_key, sp.url
            FROM speakers sp
            JOIN sitting_speakers ss ON ss.speaker_id = sp.id AND ss.active
            JOIN sitting_sources sis ON sis.sitting_id = ss.sitting_id
            JOIN data_sources ds ON ds.id = sis.data_source_id
            WHERE sp.member_id IS NULL AND sp.url IS NOT NULL
            "#,
        )
        .persistent(false)
        .fetch_all(&mut **tx)
        .await?;

        let mut candidates: HashMap<Uuid, HashSet<Uuid>> = HashMap::new();
        for (speaker_id, source_key, url) in observations {
            let source = match source_key.as_str() {
                "mzalendo-current" => msingi::DataSource::Current,
                "mzalendo-archive" => msingi::DataSource::Archive,
                _ => continue,
            };
            let identity = MemberSourceIdentity::from_observation(source, &url);
            let member_ids: Vec<(Uuid,)> = sqlx::query_as(
                r#"
                SELECT DISTINCT ms.member_id
                FROM member_sources ms
                JOIN data_sources ds ON ds.id = ms.data_source_id
                WHERE ds.source_key = $1
                  AND (($2::TEXT IS NOT NULL AND ms.external_key = $2)
                       OR ms.normalized_url = $3)
                "#,
            )
            .persistent(false)
            .bind(&identity.source_key)
            .bind(identity.external_key.as_deref())
            .bind(&identity.normalized_url)
            .fetch_all(&mut **tx)
            .await?;
            candidates
                .entry(speaker_id)
                .or_default()
                .extend(member_ids.into_iter().map(|(member_id,)| member_id));
        }

        let mut linked = 0;
        for (speaker_id, member_ids) in candidates {
            if let Some(member_id) = member_ids.iter().copied().next()
                && member_ids.len() == 1
            {
                linked += sqlx::query(
                    "UPDATE speakers SET member_id = $1 WHERE id = $2 AND member_id IS NULL",
                )
                .persistent(false)
                .bind(member_id)
                .bind(speaker_id)
                .execute(&mut **tx)
                .await?
                .rows_affected();
            }
        }
        Ok(linked)
    }
}

#[async_trait]
impl DataStore for PostgresStore {
    async fn migrate(&self) -> Result<()> {
        sqlx::raw_sql(MIGRATIONS).execute(&self.pool).await?;
        Ok(())
    }

    async fn start_ingestion_run(
        &self,
        source_key: &str,
        metadata: serde_json::Value,
    ) -> Result<Uuid> {
        let run_id = sqlx::query_scalar(
            r#"
            INSERT INTO ingestion_runs (data_source_id, status, started_at, error_metadata)
            SELECT id, 'running', now(), $2
            FROM data_sources
            WHERE source_key = $1
            RETURNING id
            "#,
        )
        .persistent(false)
        .bind(source_key)
        .bind(metadata)
        .fetch_one(&self.pool)
        .await?;
        Ok(run_id)
    }

    async fn finish_ingestion_run(
        &self,
        run_id: Uuid,
        completion: &IngestionRunCompletion,
    ) -> Result<()> {
        completion.validate()?;
        let result = sqlx::query(
            r#"
            UPDATE ingestion_runs SET
                status = $1,
                discovered_count = $2,
                processed_count = $3,
                succeeded_count = $4,
                skipped_count = $5,
                failed_count = $6,
                error_message = $7,
                error_metadata = COALESCE(error_metadata, '{}'::jsonb) || $8,
                finished_at = now(),
                updated_at = now()
            WHERE id = $9 AND status = 'running' AND finished_at IS NULL
            "#,
        )
        .persistent(false)
        .bind(completion.status.as_str())
        .bind(completion.discovered as i64)
        .bind(completion.processed as i64)
        .bind(completion.succeeded as i64)
        .bind(completion.skipped as i64)
        .bind(completion.failed as i64)
        .bind(completion.error_message.as_deref())
        .bind(&completion.error_metadata)
        .bind(run_id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(crate::IngestError::Store(format!(
                "ingestion run {run_id} is not running"
            )));
        }
        Ok(())
    }

    async fn reconcile_sitting(
        &self,
        sitting: &HansardSitting,
        parliament: &str,
        speakers: &[(SpeakerRecord, u32)],
        bill_mentions: &[ExtractedBillMention],
        topics: &[ExtractedTopic],
    ) -> Result<SittingReconciliation> {
        let mut tx = self.pool.begin().await?;
        let sitting_id = Self::upsert_sitting_in_tx(&mut tx, sitting, parliament).await?;

        // Inactivation first makes the final active set exactly match this
        // extraction snapshot. It remains invisible until the transaction commits.
        for sql in [
            "UPDATE sitting_speakers SET active = false WHERE sitting_id = $1 AND active",
            "UPDATE bill_mention_speakers bms SET active = false FROM bill_mentions bm WHERE bms.bill_mention_id = bm.id AND bm.sitting_id = $1 AND bms.active",
            "UPDATE bill_mentions SET active = false WHERE sitting_id = $1 AND active",
            "UPDATE topic_speakers ts SET active = false FROM topics t WHERE ts.topic_id = t.id AND t.sitting_id = $1 AND ts.active",
            "UPDATE topics SET active = false WHERE sitting_id = $1 AND active",
        ] {
            sqlx::query(sql)
                .persistent(false)
                .bind(sitting_id)
                .execute(&mut *tx)
                .await?;
        }

        for (speaker, speech_count) in speakers {
            let (speaker_id,): (Uuid,) = sqlx::query_as(
                r#"
                INSERT INTO speakers (id, name, url, house, parliament)
                VALUES (uuid_generate_v4(), $1, $2, $3, $4)
                ON CONFLICT (name, url, house, parliament) DO UPDATE
                    SET name = EXCLUDED.name
                RETURNING id
                "#,
            )
            .persistent(false)
            .bind(&speaker.name)
            .bind(speaker.url.as_deref())
            .bind(sitting.house.to_string())
            .bind(parliament)
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query(
                r#"
                INSERT INTO sitting_speakers
                    (sitting_id, speaker_id, speech_count, active, input_hash)
                VALUES ($1, $2, $3, true, md5($3::text))
                ON CONFLICT (sitting_id, speaker_id) DO UPDATE SET
                    speech_count = EXCLUDED.speech_count,
                    active = true,
                    last_seen_at = now(),
                    input_hash = EXCLUDED.input_hash
                "#,
            )
            .persistent(false)
            .bind(sitting_id)
            .bind(speaker_id)
            .bind(*speech_count as i32)
            .execute(&mut *tx)
            .await?;
        }

        for mention in bill_mentions {
            let (bill_id,): (Uuid,) = sqlx::query_as(
                r#"
                INSERT INTO bills (id, name, bill_number, year, sponsor, updated_at)
                VALUES (uuid_generate_v4(), $1, $2, $3, $4, now())
                ON CONFLICT (name) DO UPDATE SET
                    bill_number = COALESCE(EXCLUDED.bill_number, bills.bill_number),
                    year = COALESCE(EXCLUDED.year, bills.year),
                    sponsor = COALESCE(EXCLUDED.sponsor, bills.sponsor),
                    updated_at = now()
                RETURNING id
                "#,
            )
            .persistent(false)
            .bind(&mention.bill.name)
            .bind(mention.bill.bill_number.as_deref())
            .bind(mention.bill.year)
            .bind(mention.bill.sponsor.as_deref())
            .fetch_one(&mut *tx)
            .await?;

            let (mention_id,): (Uuid,) = sqlx::query_as(
                r#"
                INSERT INTO bill_mentions
                    (id, bill_id, sitting_id, house, date, stage, section_title,
                     speech_count, active)
                VALUES (uuid_generate_v4(), $1, $2, $3, $4, $5, $6, $7, true)
                ON CONFLICT (bill_id, sitting_id, stage) DO UPDATE SET
                    house = EXCLUDED.house,
                    date = EXCLUDED.date,
                    section_title = EXCLUDED.section_title,
                    speech_count = EXCLUDED.speech_count,
                    active = true,
                    last_seen_at = now()
                RETURNING id
                "#,
            )
            .persistent(false)
            .bind(bill_id)
            .bind(sitting_id)
            .bind(sitting.house.to_string())
            .bind(sitting.date)
            .bind(mention.stage.as_deref())
            .bind(&mention.section_title)
            .bind(mention.speech_count as i32)
            .fetch_one(&mut *tx)
            .await?;

            for contributor in &mention.contributors {
                let (speaker_id,): (Uuid,) = sqlx::query_as(
                    r#"
                    INSERT INTO speakers (id, name, url, house, parliament)
                    VALUES (uuid_generate_v4(), $1, $2, $3, $4)
                    ON CONFLICT (name, url, house, parliament) DO UPDATE
                        SET name = EXCLUDED.name
                    RETURNING id
                    "#,
                )
                .persistent(false)
                .bind(&contributor.name)
                .bind(contributor.url.as_deref())
                .bind(sitting.house.to_string())
                .bind(parliament)
                .fetch_one(&mut *tx)
                .await?;
                sqlx::query(
                    r#"
                    INSERT INTO bill_mention_speakers
                        (bill_mention_id, speaker_id, speech_count, contributions_text,
                         active, input_hash)
                    VALUES ($1, $2, $3, $4, true,
                            md5($3::text || chr(31) || COALESCE($4, '')))
                    ON CONFLICT (bill_mention_id, speaker_id) DO UPDATE SET
                        summary_stale_at = CASE
                            WHEN bill_mention_speakers.summary IS NOT NULL
                             AND bill_mention_speakers.input_hash IS DISTINCT FROM EXCLUDED.input_hash
                            THEN COALESCE(bill_mention_speakers.summary_stale_at, now())
                            ELSE bill_mention_speakers.summary_stale_at
                        END,
                        speech_count = EXCLUDED.speech_count,
                        contributions_text = EXCLUDED.contributions_text,
                        active = true,
                        last_seen_at = now(),
                        input_hash = EXCLUDED.input_hash
                    "#,
                )
                .persistent(false)
                .bind(mention_id)
                .bind(speaker_id)
                .bind(contributor.speech_count as i32)
                .bind(&contributor.contributions_text)
                .execute(&mut *tx)
                .await?;
            }
        }

        for topic in topics {
            let (topic_id,): (Uuid,) = sqlx::query_as(
                r#"
                INSERT INTO topics
                    (id, sitting_id, section_type, title, speech_count, active)
                VALUES (uuid_generate_v4(), $1, $2, $3, $4, true)
                ON CONFLICT (sitting_id, section_type, title) DO UPDATE SET
                    speech_count = EXCLUDED.speech_count,
                    active = true,
                    last_seen_at = now()
                RETURNING id
                "#,
            )
            .persistent(false)
            .bind(sitting_id)
            .bind(&topic.section_type)
            .bind(&topic.title)
            .bind(topic.speech_count as i32)
            .fetch_one(&mut *tx)
            .await?;

            for contributor in &topic.contributors {
                let (speaker_id,): (Uuid,) = sqlx::query_as(
                    r#"
                    INSERT INTO speakers (id, name, url, house, parliament)
                    VALUES (uuid_generate_v4(), $1, $2, $3, $4)
                    ON CONFLICT (name, url, house, parliament) DO UPDATE
                        SET name = EXCLUDED.name
                    RETURNING id
                    "#,
                )
                .persistent(false)
                .bind(&contributor.speaker.name)
                .bind(contributor.speaker.url.as_deref())
                .bind(sitting.house.to_string())
                .bind(parliament)
                .fetch_one(&mut *tx)
                .await?;
                sqlx::query(
                    r#"
                    INSERT INTO topic_speakers
                        (topic_id, speaker_id, speech_count, contributions_text, active, input_hash)
                    VALUES ($1, $2, $3, $4, true,
                            md5($3::text || chr(31) || COALESCE($4, '')))
                    ON CONFLICT (topic_id, speaker_id) DO UPDATE SET
                        summary_stale_at = CASE
                            WHEN topic_speakers.summary IS NOT NULL
                             AND topic_speakers.input_hash IS DISTINCT FROM EXCLUDED.input_hash
                            THEN COALESCE(topic_speakers.summary_stale_at, now())
                            ELSE topic_speakers.summary_stale_at
                        END,
                        speech_count = EXCLUDED.speech_count,
                        contributions_text = EXCLUDED.contributions_text,
                        active = true,
                        last_seen_at = now(),
                        input_hash = EXCLUDED.input_hash
                    "#,
                )
                .persistent(false)
                .bind(topic_id)
                .bind(speaker_id)
                .bind(contributor.speech_count as i32)
                .bind(&contributor.contributions_text)
                .execute(&mut *tx)
                .await?;
            }
        }

        // Parent hashes include the active contributor hashes, so appearance
        // and journey summaries become stale when contribution input changes.
        sqlx::query(
            r#"
            WITH hashes AS (
                SELECT bm.id,
                       md5(bm.bill_id::text || chr(31) || COALESCE(bm.stage, '<NULL>') || chr(31) ||
                           bm.section_title || chr(31) || bm.speech_count::text || chr(31) ||
                           COALESCE(string_agg(bms.speaker_id::text || ':' || bms.input_hash, ','
                                               ORDER BY bms.speaker_id) FILTER (WHERE bms.active), '')) AS input_hash
                FROM bill_mentions bm
                LEFT JOIN bill_mention_speakers bms ON bms.bill_mention_id = bm.id
                WHERE bm.sitting_id = $1 AND bm.active
                GROUP BY bm.id
            )
            UPDATE bill_mentions bm SET
                summary_stale_at = CASE
                    WHEN bm.summary IS NOT NULL AND bm.input_hash IS DISTINCT FROM hashes.input_hash
                    THEN COALESCE(bm.summary_stale_at, now()) ELSE bm.summary_stale_at END,
                input_hash = hashes.input_hash
            FROM hashes WHERE bm.id = hashes.id
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
            WITH hashes AS (
                SELECT t.id,
                       md5(t.section_type || chr(31) || t.title || chr(31) || t.speech_count::text || chr(31) ||
                           COALESCE(string_agg(ts.speaker_id::text || ':' || ts.input_hash, ','
                                               ORDER BY ts.speaker_id) FILTER (WHERE ts.active), '')) AS input_hash
                FROM topics t
                LEFT JOIN topic_speakers ts ON ts.topic_id = t.id
                WHERE t.sitting_id = $1 AND t.active
                GROUP BY t.id
            )
            UPDATE topics t SET
                summary_stale_at = CASE
                    WHEN t.summary IS NOT NULL AND t.input_hash IS DISTINCT FROM hashes.input_hash
                    THEN COALESCE(t.summary_stale_at, now()) ELSE t.summary_stale_at END,
                input_hash = hashes.input_hash
            FROM hashes WHERE t.id = hashes.id
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
            WITH touched_bills AS (
                SELECT DISTINCT bill_id FROM bill_mentions WHERE sitting_id = $1
            ), hashes AS (
                SELECT b.id,
                       md5(COALESCE(string_agg(bm.id::text || ':' || bm.input_hash, ','
                                               ORDER BY bm.date, bm.id) FILTER (WHERE bm.active), '')) AS input_hash
                FROM bills b
                JOIN touched_bills tb ON tb.bill_id = b.id
                LEFT JOIN bill_mentions bm ON bm.bill_id = b.id
                GROUP BY b.id
            )
            UPDATE bills b SET
                summary_stale_at = CASE
                    WHEN b.summary IS NOT NULL AND b.summary_input_hash IS DISTINCT FROM hashes.input_hash
                    THEN COALESCE(b.summary_stale_at, now()) ELSE b.summary_stale_at END,
                summary_input_hash = CASE WHEN b.summary IS NULL THEN hashes.input_hash ELSE b.summary_input_hash END
            FROM hashes WHERE b.id = hashes.id
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .execute(&mut *tx)
        .await?;

        let speakers_linked =
            Self::link_sitting_speakers_in_tx(&mut tx, sitting_id, sitting.source).await?;
        tx.commit().await?;
        Ok(SittingReconciliation {
            sitting_id,
            speakers_linked,
        })
    }

    async fn list_ingested_sitting_sources(&self) -> Result<Vec<SittingSourceIdentity>> {
        let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
            r#"
            SELECT ds.source_key, ss.source_url,
                   COALESCE(ss.normalized_url, regexp_replace(ss.source_url, '/+$', '')),
                   ss.external_key
            FROM sitting_sources ss
            JOIN data_sources ds ON ds.id = ss.data_source_id
            "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(source_key, source_url, normalized_url, external_key)| SittingSourceIdentity {
                    source_key,
                    source_url,
                    normalized_url,
                    external_key,
                },
            )
            .collect())
    }

    async fn store_sitting_embedding(&self, sitting_id: Uuid, embedding: Vec<f32>) -> Result<()> {
        // Store as JSON array; swap to pgvector REAL[] once the extension is added.
        let json = serde_json::to_value(&embedding)?;
        sqlx::query("UPDATE sittings SET embedding = $1::jsonb WHERE id = $2")
            .persistent(false)
            .bind(&json)
            .bind(sitting_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn pending_bill_summaries(&self, limit: u32) -> Result<Vec<PendingBillSummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                Uuid,
                Option<String>,
                String,
                NaiveDate,
                String,
                Option<String>,
                String,
            ),
        >(
            r#"
            SELECT bms.bill_mention_id, bms.speaker_id,
                   m.name, b.name, bm.date, bm.house, bm.stage,
                   bms.contributions_text
            FROM bill_mention_speakers bms
            JOIN bill_mentions bm ON bm.id = bms.bill_mention_id
            JOIN bills b          ON b.id  = bm.bill_id
            JOIN speakers sp      ON sp.id = bms.speaker_id
            LEFT JOIN members m   ON m.id  = sp.member_id
            WHERE bms.contributions_text IS NOT NULL
              AND bms.active AND bm.active
              AND (bms.summary IS NULL OR bms.summary_stale_at IS NOT NULL)
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    bill_mention_id,
                    speaker_id,
                    member_name,
                    bill_name,
                    date,
                    house,
                    stage,
                    contributions_text,
                )| {
                    PendingBillSummary {
                        bill_mention_id,
                        speaker_id,
                        member_name,
                        bill_name,
                        date,
                        house,
                        stage,
                        contributions_text,
                    }
                },
            )
            .collect())
    }

    async fn store_bill_mention_summary(
        &self,
        bill_mention_id: Uuid,
        speaker_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE bill_mention_speakers SET
                summary = $1, summary_model = $2,
                summary_input_hash = input_hash,
                summary_generated_at = now(),
                summary_stale_at = NULL
            WHERE bill_mention_id = $3 AND speaker_id = $4
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(bill_mention_id)
        .bind(speaker_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn pending_topic_summaries(&self, limit: u32) -> Result<Vec<PendingTopicSummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                Uuid,
                Option<String>,
                String,
                String,
                NaiveDate,
                String,
                String,
            ),
        >(
            r#"
            SELECT ts.topic_id, ts.speaker_id,
                   m.name, t.title, t.section_type, s.date, s.house,
                   ts.contributions_text
            FROM topic_speakers ts
            JOIN topics t         ON t.id  = ts.topic_id
            JOIN sittings s       ON s.id  = t.sitting_id
            JOIN speakers sp      ON sp.id = ts.speaker_id
            LEFT JOIN members m   ON m.id  = sp.member_id
            WHERE ts.contributions_text IS NOT NULL
              AND ts.active AND t.active
              AND (ts.summary IS NULL OR ts.summary_stale_at IS NOT NULL)
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    topic_id,
                    speaker_id,
                    member_name,
                    topic_title,
                    section_type,
                    date,
                    house,
                    contributions_text,
                )| {
                    PendingTopicSummary {
                        topic_id,
                        speaker_id,
                        member_name,
                        topic_title,
                        section_type,
                        date,
                        house,
                        contributions_text,
                    }
                },
            )
            .collect())
    }

    async fn store_topic_summary(
        &self,
        topic_id: Uuid,
        speaker_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE topic_speakers SET
                summary = $1, summary_model = $2,
                summary_input_hash = input_hash,
                summary_generated_at = now(),
                summary_stale_at = NULL
            WHERE topic_id = $3 AND speaker_id = $4
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(topic_id)
        .bind(speaker_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn pending_topic_appearance_summaries(
        &self,
        limit: u32,
    ) -> Result<Vec<PendingTopicAppearanceSummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                String,
                NaiveDate,
                String,
                String,
                serde_json::Value,
            ),
        >(
            r#"
            SELECT t.id, t.title, t.section_type, s.date, s.house, s.session_type, s.raw_json
            FROM topics t
            JOIN sittings s ON s.id = t.sitting_id
            WHERE t.active AND t.speech_count > 0
              AND (t.summary IS NULL OR t.summary_stale_at IS NOT NULL)
            ORDER BY s.date DESC
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(id, title, section_type, date, house, session_type, raw_json)| {
                    PendingTopicAppearanceSummary {
                        topic_id: id,
                        title,
                        section_type,
                        date,
                        house,
                        session_type,
                        sitting_raw_json: raw_json,
                    }
                },
            )
            .collect())
    }

    async fn store_topic_appearance_summary(
        &self,
        topic_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE topics SET
                summary = $1, summary_model = $2,
                summary_input_hash = input_hash,
                summary_generated_at = now(),
                summary_stale_at = NULL
            WHERE id = $3
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(topic_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn upsert_member(&self, member: &MemberRecord) -> Result<Uuid> {
        let identity = MemberSourceIdentity::from_member(member);
        let mut tx = self.pool.begin().await?;
        let (data_source_id,): (Uuid,) =
            sqlx::query_as("SELECT id FROM data_sources WHERE source_key = $1 FOR UPDATE")
                .persistent(false)
                .bind(&identity.source_key)
                .fetch_one(&mut *tx)
                .await?;

        let mut resolved: Option<(Uuid, Uuid)> = None;
        if let Some(external_key) = identity.external_key.as_deref() {
            resolved = sqlx::query_as(FIND_MEMBER_SOURCE_BY_EXTERNAL_KEY_SQL)
                .persistent(false)
                .bind(data_source_id)
                .bind(external_key)
                .fetch_optional(&mut *tx)
                .await?;
        }
        if resolved.is_none() {
            resolved = sqlx::query_as(FIND_MEMBER_SOURCE_BY_URL_SQL)
                .persistent(false)
                .bind(data_source_id)
                .bind(&identity.normalized_url)
                .fetch_optional(&mut *tx)
                .await?;
        }

        let (member_id, member_source_id) = if let Some((member_id, source_id)) = resolved {
            (member_id, Some(source_id))
        } else {
            let candidates: Vec<(Uuid,)> = sqlx::query_as(FIND_CANONICAL_MEMBER_SQL)
                .persistent(false)
                .bind(normalize_member_name(&member.name))
                .bind(&member.house)
                .bind(&member.parliament)
                .bind(member.constituency.as_deref())
                .fetch_all(&mut *tx)
                .await?;

            if let [(member_id,)] = candidates.as_slice() {
                (*member_id, None)
            } else {
                let (member_id,): (Uuid,) = sqlx::query_as(
                    r#"
                    INSERT INTO members (id, name, url, house, parliament, role, constituency)
                    VALUES (uuid_generate_v4(), $1, $2, $3, $4, $5, $6)
                    RETURNING id
                    "#,
                )
                .persistent(false)
                .bind(&member.name)
                .bind(&member.url)
                .bind(&member.house)
                .bind(&member.parliament)
                .bind(member.role.as_deref())
                .bind(member.constituency.as_deref())
                .fetch_one(&mut *tx)
                .await?;
                (member_id, None)
            }
        };

        sqlx::query(UPDATE_CANONICAL_MEMBER_SQL)
            .persistent(false)
            .bind(&member.name)
            .bind(member.role.as_deref())
            .bind(member.constituency.as_deref())
            .bind(member.county.as_deref())
            .bind(member_id)
            .execute(&mut *tx)
            .await?;

        let raw_metadata = serde_json::json!({
            "house": member.house,
            "parliament": member.parliament,
            "role": member.role,
            "constituency": member.constituency,
            "county": member.county,
        });
        if let Some(source_id) = member_source_id {
            sqlx::query(
                r#"
                UPDATE member_sources SET
                    source_url = $1,
                    normalized_url = $2,
                    external_key = COALESCE($3, external_key),
                    raw_metadata = $4,
                    last_seen_at = now()
                WHERE id = $5
                "#,
            )
            .persistent(false)
            .bind(&identity.source_url)
            .bind(&identity.normalized_url)
            .bind(identity.external_key.as_deref())
            .bind(&raw_metadata)
            .bind(source_id)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(INSERT_MEMBER_SOURCE_SQL)
                .persistent(false)
                .bind(member_id)
                .bind(data_source_id)
                .bind(identity.external_key.as_deref())
                .bind(&identity.source_url)
                .bind(&identity.normalized_url)
                .bind(&raw_metadata)
                .execute(&mut *tx)
                .await?;
        }

        tx.commit().await?;
        Ok(member_id)
    }

    async fn list_member_urls(&self) -> Result<Vec<(Uuid, String)>> {
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            r#"
            WITH latest_roster AS (
                SELECT ir.started_at
                FROM ingestion_runs ir
                JOIN data_sources ds ON ds.id = ir.data_source_id
                WHERE ds.source_key = 'mzalendo-current'
                  AND ir.status = 'succeeded'
                  AND ir.error_metadata->>'operation' = 'members'
                ORDER BY ir.finished_at DESC
                LIMIT 1
            )
            SELECT DISTINCT ON (m.id) m.id, ms.source_url
            FROM latest_roster lr
            JOIN member_sources ms ON ms.last_seen_at >= lr.started_at
            JOIN data_sources ds ON ds.id = ms.data_source_id
            JOIN members m ON m.id = ms.member_id
            WHERE ds.source_key = 'mzalendo-current'
            ORDER BY m.id, ms.last_seen_at DESC
            "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn list_all_member_urls(&self) -> Result<Vec<(Uuid, String)>> {
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            r#"
            SELECT DISTINCT ON (m.id) m.id, ms.source_url
            FROM members m
            JOIN member_sources ms ON ms.member_id = m.id
            JOIN data_sources ds ON ds.id = ms.data_source_id
            WHERE ds.source_key = 'mzalendo-current'
            ORDER BY m.id, ms.last_seen_at DESC
            "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn list_bill_identities(&self) -> Result<Vec<BillIdentity>> {
        let rows: Vec<(Uuid, String, Option<String>, Option<i32>)> = sqlx::query_as(
            r#"
            SELECT id, name, bill_number, year
            FROM bills
            ORDER BY year DESC NULLS LAST
            "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, name, bill_number, year)| BillIdentity {
                id,
                name,
                bill_number,
                year,
            })
            .collect())
    }

    async fn store_bill_tracker(
        &self,
        bill_id: Uuid,
        entry: &msingi::BillTrackerEntry,
    ) -> Result<()> {
        let history = serde_json::to_value(&entry.history)?;
        // Stage is replaced outright, not merged: a stale date attached to a
        // stage the bill has moved past would be worse than no date.
        sqlx::query(
            r#"
            UPDATE bills SET
                tracker_url      = $1,
                stage            = $2,
                stage_kind       = $3,
                stage_date       = $4,
                stage_history    = $5,
                stage_checked_at = now()
            WHERE id = $6
            "#,
        )
        .persistent(false)
        .bind(&entry.tracker_url)
        .bind(entry.stage.as_deref())
        .bind(entry.stage_kind.as_str())
        .bind(entry.stage_date)
        .bind(&history)
        .bind(bill_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn clear_stale_bill_stages(&self, keep: &[Uuid]) -> Result<u64> {
        let result = sqlx::query(
            r#"
            UPDATE bills SET
                tracker_url      = NULL,
                stage            = NULL,
                stage_kind       = NULL,
                stage_date       = NULL,
                stage_history    = NULL,
                stage_checked_at = NULL
            WHERE tracker_url IS NOT NULL
              AND NOT (id = ANY($1))
            "#,
        )
        .persistent(false)
        .bind(keep)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    async fn store_bill_document(
        &self,
        bill_id: Uuid,
        document: Option<&msingi::BillDocument>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE bills SET
                document_url        = $1,
                document_kind       = $2,
                document_checked_at = now()
            WHERE id = $3
            "#,
        )
        .persistent(false)
        .bind(document.map(|d| d.url.as_str()))
        .bind(document.map(|d| d.kind.as_str()))
        .bind(bill_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_bills_needing_documents(&self, max_age_days: i64) -> Result<Vec<(Uuid, String)>> {
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            r#"
            SELECT id, tracker_url
            FROM bills
            WHERE tracker_url IS NOT NULL
              AND (
                    document_checked_at IS NULL
                 OR document_checked_at < now() - make_interval(days => $1::int)
              )
            ORDER BY document_checked_at NULLS FIRST, id
            "#,
        )
        .persistent(false)
        .bind(max_age_days)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn list_bills_for_naming(&self) -> Result<Vec<BillNamingState>> {
        let rows: Vec<(
            Uuid,
            String,
            Option<String>,
            Option<i32>,
            Option<NaiveDate>,
            Option<String>,
            i64,
            Option<chrono::DateTime<chrono::Utc>>,
        )> = sqlx::query_as(
            r#"
            SELECT b.id, b.name, b.bill_number, b.year,
                   (SELECT min(bm.date) FROM bill_mentions bm WHERE bm.bill_id = b.id),
                   b.tracker_url,
                   (SELECT count(*) FROM bill_mentions bm WHERE bm.bill_id = b.id),
                   b.name_checked_at
            FROM bills b
            ORDER BY b.id
            "#,
        )
        .persistent(false)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(id, name, bill_number, year, first_debate, tracker_url, debates, checked)| {
                    BillNamingState {
                        id,
                        name,
                        bill_number,
                        year,
                        debated_year: first_debate.map(|date| date.year()),
                        tracker_url,
                        mention_count: debates,
                        name_checked_at: checked,
                    }
                },
            )
            .collect())
    }

    async fn apply_bill_names(&self, plan: &BillNamePlan, checked: &[Uuid]) -> Result<(u64, u64)> {
        if plan.renames.is_empty() && plan.merges.is_empty() && checked.is_empty() {
            return Ok((0, 0));
        }
        let mut tx = self.pool.begin().await?;

        if !plan.merges.is_empty() {
            let duplicates: Vec<Uuid> = plan.merges.iter().map(|merge| merge.duplicate).collect();
            let survivors: Vec<Uuid> = plan.merges.iter().map(|merge| merge.survivor).collect();

            sqlx::query(
                r#"
                CREATE TEMP TABLE bill_merge_map (
                    duplicate UUID PRIMARY KEY,
                    survivor  UUID NOT NULL
                ) ON COMMIT DROP
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                r#"
                INSERT INTO bill_merge_map (duplicate, survivor)
                SELECT * FROM UNNEST($1::uuid[], $2::uuid[])
                "#,
            )
            .persistent(false)
            .bind(&duplicates)
            .bind(&survivors)
            .execute(&mut *tx)
            .await?;

            // Two bills named for the same debate can hold the same mention
            // slot. Those mentions fold into one row before the rest move.
            sqlx::query(
                r#"
                CREATE TEMP TABLE bill_mention_map (
                    duplicate UUID PRIMARY KEY,
                    survivor  UUID NOT NULL
                ) ON COMMIT DROP
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                r#"
                WITH slots AS (
                    SELECT bm.id, bm.sitting_id, bm.stage,
                           COALESCE(m.survivor, bm.bill_id) AS survivor,
                           (m.duplicate IS NULL) AS on_survivor
                    FROM bill_mentions bm
                    LEFT JOIN bill_merge_map m ON m.duplicate = bm.bill_id
                    WHERE bm.bill_id IN (SELECT duplicate FROM bill_merge_map)
                       OR bm.bill_id IN (SELECT survivor FROM bill_merge_map)
                ), ranked AS (
                    SELECT id,
                           first_value(id) OVER (
                               PARTITION BY survivor, sitting_id, stage
                               ORDER BY on_survivor DESC, id
                           ) AS target
                    FROM slots
                )
                INSERT INTO bill_mention_map (duplicate, survivor)
                SELECT id, target FROM ranked WHERE id <> target
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                r#"
                WITH totals AS (
                    SELECT mm.survivor,
                           sum(dm.speech_count)::int AS speech_count,
                           bool_or(dm.active) AS active,
                           (array_agg(dm.section_title
                                      ORDER BY length(dm.section_title) DESC))[1]
                               AS section_title
                    FROM bill_mention_map mm
                    JOIN bill_mentions dm ON dm.id = mm.duplicate
                    GROUP BY mm.survivor
                ), moved AS (
                    SELECT DISTINCT ON (mm.survivor)
                           mm.survivor, dm.summary, dm.summary_model,
                           dm.summary_input_hash, dm.summary_prompt_version,
                           dm.summary_generated_at, dm.summary_stale_at
                    FROM bill_mention_map mm
                    JOIN bill_mentions dm ON dm.id = mm.duplicate
                    WHERE dm.summary IS NOT NULL
                    ORDER BY mm.survivor, dm.summary_generated_at DESC NULLS LAST
                )
                UPDATE bill_mentions sm SET
                    speech_count = sm.speech_count + t.speech_count,
                    section_title = CASE
                        WHEN length(t.section_title) > length(sm.section_title)
                        THEN t.section_title ELSE sm.section_title END,
                    active = sm.active OR t.active,
                    summary = COALESCE(sm.summary, mv.summary),
                    summary_model = CASE WHEN sm.summary IS NULL
                        THEN mv.summary_model ELSE sm.summary_model END,
                    summary_input_hash = CASE WHEN sm.summary IS NULL
                        THEN mv.summary_input_hash ELSE sm.summary_input_hash END,
                    summary_prompt_version = CASE WHEN sm.summary IS NULL
                        THEN mv.summary_prompt_version ELSE sm.summary_prompt_version END,
                    summary_generated_at = CASE WHEN sm.summary IS NULL
                        THEN mv.summary_generated_at ELSE sm.summary_generated_at END,
                    -- The merged row is a new input, so an existing summary
                    -- has to be regenerated rather than trusted.
                    summary_stale_at = CASE WHEN sm.summary IS NOT NULL
                        THEN now() ELSE mv.summary_stale_at END
                FROM totals t
                LEFT JOIN moved mv ON mv.survivor = t.survivor
                WHERE sm.id = t.survivor
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;

            // One speaker can appear in both rows. Aggregate first so the
            // upsert never touches the same key twice.
            sqlx::query(
                r#"
                INSERT INTO bill_mention_speakers AS bms (
                    bill_mention_id, speaker_id, speech_count, contributions_text,
                    active, first_seen_at, last_seen_at, input_hash
                )
                SELECT mm.survivor, d.speaker_id,
                       sum(d.speech_count)::int,
                       string_agg(DISTINCT d.contributions_text, E'\n'),
                       bool_or(d.active),
                       min(d.first_seen_at),
                       max(d.last_seen_at),
                       max(d.input_hash)
                FROM bill_mention_map mm
                JOIN bill_mention_speakers d ON d.bill_mention_id = mm.duplicate
                GROUP BY mm.survivor, d.speaker_id
                ON CONFLICT (bill_mention_id, speaker_id) DO UPDATE SET
                    -- Colliding mentions come from different sections, so
                    -- counts add up unless the same speech was copied twice.
                    speech_count = CASE
                        WHEN strpos(bms.contributions_text,
                                    EXCLUDED.contributions_text) > 0
                        THEN greatest(bms.speech_count, EXCLUDED.speech_count)
                        ELSE bms.speech_count + EXCLUDED.speech_count
                    END,
                    contributions_text = CASE
                        WHEN bms.contributions_text IS NULL
                        THEN EXCLUDED.contributions_text
                        WHEN EXCLUDED.contributions_text IS NULL
                        THEN bms.contributions_text
                        WHEN strpos(bms.contributions_text,
                                    EXCLUDED.contributions_text) > 0
                        THEN bms.contributions_text
                        ELSE concat_ws(E'\n', bms.contributions_text,
                                       EXCLUDED.contributions_text)
                    END,
                    summary_stale_at = CASE WHEN bms.summary IS NOT NULL
                        THEN now() ELSE bms.summary_stale_at END,
                    first_seen_at = least(bms.first_seen_at, EXCLUDED.first_seen_at),
                    last_seen_at = greatest(bms.last_seen_at, EXCLUDED.last_seen_at),
                    active = bms.active OR EXCLUDED.active
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                r#"
                DELETE FROM bill_mentions
                WHERE id IN (SELECT duplicate FROM bill_mention_map)
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                r#"
                UPDATE bill_mentions bm SET bill_id = m.survivor
                FROM bill_merge_map m
                WHERE bm.bill_id = m.duplicate
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;

            // Keep whatever the survivor was missing. When both rows have a
            // journey summary the survivor's stands and the other is stale.
            sqlx::query(
                r#"
                UPDATE bills b SET
                    bill_number = COALESCE(b.bill_number, d.bill_number),
                    year = COALESCE(b.year, d.year),
                    sponsor = COALESCE(b.sponsor, d.sponsor),
                    sponsor_id = COALESCE(b.sponsor_id, d.sponsor_id),
                    tracker_url = COALESCE(b.tracker_url, d.tracker_url),
                    stage = COALESCE(b.stage, d.stage),
                    stage_kind = COALESCE(b.stage_kind, d.stage_kind),
                    stage_date = COALESCE(b.stage_date, d.stage_date),
                    stage_history = COALESCE(b.stage_history, d.stage_history),
                    stage_checked_at = greatest(
                        b.stage_checked_at, d.stage_checked_at),
                    document_url = COALESCE(b.document_url, d.document_url),
                    document_kind = COALESCE(b.document_kind, d.document_kind),
                    document_checked_at = greatest(
                        b.document_checked_at, d.document_checked_at),
                    name_source = COALESCE(b.name_source, d.name_source),
                    name_checked_at = greatest(
                        b.name_checked_at, d.name_checked_at),
                    news_checked_at = NULL,
                    summary = COALESCE(b.summary, d.summary),
                    summary_model = CASE WHEN b.summary IS NULL
                        THEN d.summary_model ELSE b.summary_model END,
                    summary_input_hash = CASE WHEN b.summary IS NULL
                        THEN d.summary_input_hash ELSE b.summary_input_hash END,
                    summary_prompt_version = CASE WHEN b.summary IS NULL
                        THEN d.summary_prompt_version ELSE b.summary_prompt_version END,
                    summary_generated_at = CASE WHEN b.summary IS NULL
                        THEN d.summary_generated_at ELSE b.summary_generated_at END,
                    summary_stale_at = CASE
                        WHEN b.summary IS NOT NULL THEN now()
                        ELSE d.summary_stale_at END,
                    updated_at = now()
                FROM (
                    SELECT DISTINCT ON (m.survivor)
                           m.survivor AS survivor_id, dup.*
                    FROM bill_merge_map m
                    JOIN bills dup ON dup.id = m.duplicate
                    ORDER BY m.survivor,
                             (dup.tracker_url IS NULL),
                             (dup.bill_number IS NULL),
                             dup.updated_at DESC
                ) d
                WHERE b.id = d.survivor_id
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                r#"
                INSERT INTO bill_news (bill_id, article_id, model, linked_at)
                SELECT m.survivor, n.article_id, n.model, n.linked_at
                FROM bill_news n
                JOIN bill_merge_map m ON m.duplicate = n.bill_id
                ON CONFLICT (bill_id, article_id) DO NOTHING
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                r#"
                DELETE FROM bills WHERE id IN (SELECT duplicate FROM bill_merge_map)
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;
        }

        let renamed = plan.renames.len() as u64;
        if !plan.renames.is_empty() {
            let ids: Vec<Uuid> = plan.renames.iter().map(|rename| rename.bill_id).collect();
            let names: Vec<&str> = plan
                .renames
                .iter()
                .map(|rename| rename.name.as_str())
                .collect();
            let sources: Vec<Option<&str>> = plan
                .renames
                .iter()
                .map(|rename| rename.source.as_str())
                .collect();

            sqlx::query(
                r#"
                CREATE TEMP TABLE bill_rename_map (
                    id     UUID PRIMARY KEY,
                    name   TEXT NOT NULL,
                    source TEXT
                ) ON COMMIT DROP
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                r#"
                INSERT INTO bill_rename_map (id, name, source)
                SELECT * FROM UNNEST($1::uuid[], $2::text[], $3::text[])
                "#,
            )
            .persistent(false)
            .bind(&ids)
            .bind(&names)
            .bind(&sources)
            .execute(&mut *tx)
            .await?;

            // Park every renamed row on a unique placeholder first, so two
            // bills can swap names without tripping the unique constraint.
            sqlx::query(
                r#"
                UPDATE bills SET name = '__tmp__' || id::text
                WHERE id IN (SELECT id FROM bill_rename_map)
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                r#"
                UPDATE bills b SET
                    name = r.name,
                    name_source = r.source,
                    summary_stale_at = CASE WHEN b.summary IS NOT NULL
                        THEN now() ELSE b.summary_stale_at END,
                    news_checked_at = NULL,
                    updated_at = now()
                FROM bill_rename_map r
                WHERE b.id = r.id
                "#,
            )
            .persistent(false)
            .execute(&mut *tx)
            .await?;
        }

        if !checked.is_empty() {
            sqlx::query(
                r#"
                UPDATE bills SET name_checked_at = now()
                WHERE id = ANY($1::uuid[])
                "#,
            )
            .persistent(false)
            .bind(checked)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok((renamed, plan.merges.len() as u64))
    }

    async fn store_news_articles(&self, articles: &[NewsArticle]) -> Result<u64> {
        if articles.is_empty() {
            return Ok(0);
        }
        let urls: Vec<&str> = articles.iter().map(|a| a.url.as_str()).collect();
        let titles: Vec<&str> = articles.iter().map(|a| a.title.as_str()).collect();
        let outlets: Vec<&str> = articles.iter().map(|a| a.outlet.as_str()).collect();
        let published: Vec<Option<DateTime<Utc>>> =
            articles.iter().map(|a| a.published_at).collect();
        let images: Vec<Option<&str>> = articles.iter().map(|a| a.image_url.as_deref()).collect();
        let snippets: Vec<Option<&str>> = articles.iter().map(|a| a.snippet.as_deref()).collect();
        // In a transaction so the pooler keeps one server connection from
        // parse to execute; outside one, another client's statement can land
        // between them on a transaction-mode pooler.
        let mut tx = self.pool.begin().await?;
        let inserted = sqlx::query(
            r#"
            INSERT INTO news_articles (url, title, outlet, published_at, image_url, snippet)
            SELECT DISTINCT ON (url) * FROM UNNEST(
                $1::text[], $2::text[], $3::text[], $4::timestamptz[], $5::text[], $6::text[]
            ) AS a(url, title, outlet, published_at, image_url, snippet)
            ON CONFLICT (url) DO NOTHING
            "#,
        )
        .persistent(false)
        .bind(&urls)
        .bind(&titles)
        .bind(&outlets)
        .bind(&published)
        .bind(&images)
        .bind(&snippets)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(inserted)
    }

    async fn pending_bill_news(&self, limit: u32) -> Result<Vec<NewsSubject>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                Option<String>,
                String,
                NaiveDate,
                NaiveDate,
                Option<DateTime<Utc>>,
            ),
        >(
            r#"
            SELECT b.id, b.name, b.summary,
                   string_agg(DISTINCT bm.house, ', ' ORDER BY bm.house),
                   min(s.date), max(s.date), b.news_checked_at
            FROM bills b
            JOIN bill_mentions bm ON bm.bill_id = b.id AND bm.active
            JOIN sittings s ON s.id = bm.sitting_id
            GROUP BY b.id
            HAVING max(s.date) >= current_date - 90
               AND (b.news_checked_at IS NULL
                    OR b.news_checked_at < (SELECT max(first_seen_at) FROM news_articles))
            ORDER BY max(s.date) DESC
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(id, name, summary, house, first_date, last_date, checked_at)| NewsSubject {
                    kind: NewsSubjectKind::Bill,
                    id,
                    name,
                    house,
                    summary,
                    first_date,
                    last_date,
                    checked_at,
                },
            )
            .collect())
    }

    async fn pending_topic_news(&self, limit: u32) -> Result<Vec<NewsSubject>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                Option<String>,
                String,
                NaiveDate,
                Option<DateTime<Utc>>,
            ),
        >(
            r#"
            SELECT t.id, t.title, t.summary, s.house, s.date, t.news_checked_at
            FROM topics t
            JOIN sittings s ON s.id = t.sitting_id
            WHERE t.active AND t.speech_count > 0
              AND t.summary IS NOT NULL
              AND t.section_type ILIKE '%statement%'
              AND s.date >= current_date - 30
              AND (t.news_checked_at IS NULL
                   OR t.news_checked_at < (SELECT max(first_seen_at) FROM news_articles))
            ORDER BY s.date DESC
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(id, name, summary, house, date, checked_at)| NewsSubject {
                kind: NewsSubjectKind::Topic,
                id,
                name,
                house,
                summary,
                first_date: date,
                last_date: date,
                checked_at,
            })
            .collect())
    }

    async fn news_candidates(
        &self,
        subject: &NewsSubject,
        terms: &MatchTerms,
        limit: u32,
    ) -> Result<Vec<NewsArticle>> {
        let (phrase, words): (Option<&str>, Vec<&str>) = match terms {
            MatchTerms::Phrase(phrase) => (Some(phrase.as_str()), Vec::new()),
            MatchTerms::Words(words) => (None, words.iter().map(String::as_str).collect()),
        };
        let (start, end) = crate::news::match_window(subject);
        let linked = match subject.kind {
            NewsSubjectKind::Bill => {
                "SELECT 1 FROM bill_news n WHERE n.bill_id = $6 AND n.article_id = a.id"
            }
            NewsSubjectKind::Topic => {
                "SELECT 1 FROM topic_news n WHERE n.topic_id = $6 AND n.article_id = a.id"
            }
        };
        let sql = format!(
            r#"
            SELECT a.url, a.title, a.outlet, a.published_at, a.image_url, a.snippet
            FROM news_articles a
            WHERE COALESCE(a.published_at, a.first_seen_at) >= $3::date
              AND COALESCE(a.published_at, a.first_seen_at) < $4::date
              AND a.first_seen_at > COALESCE($5, '-infinity'::timestamptz)
              AND CASE WHEN $1::text IS NOT NULL
                    THEN a.search @@ phraseto_tsquery('english', $1)
                    ELSE (SELECT count(*) FROM unnest($2::text[]) w
                          WHERE a.search @@ plainto_tsquery('english', w)) >= 2
                  END
              AND NOT EXISTS ({linked})
            ORDER BY COALESCE(a.published_at, a.first_seen_at) DESC
            LIMIT $7
            "#
        );
        // A transaction pins one pooler connection; see store_news_articles.
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query_as::<
            _,
            (
                String,
                String,
                String,
                Option<DateTime<Utc>>,
                Option<String>,
                Option<String>,
            ),
        >(&sql)
        .persistent(false)
        .bind(phrase)
        .bind(&words)
        .bind(start)
        .bind(end)
        .bind(subject.checked_at)
        .bind(subject.id)
        .bind(limit as i64)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        Ok(rows
            .into_iter()
            .map(
                |(url, title, outlet, published_at, image_url, snippet)| NewsArticle {
                    url,
                    title,
                    outlet,
                    published_at,
                    image_url,
                    snippet,
                },
            )
            .collect())
    }

    async fn store_news_links(
        &self,
        subject: &NewsSubject,
        urls: &[String],
        model: &str,
        checked_at: DateTime<Utc>,
    ) -> Result<()> {
        let (link, mark) = match subject.kind {
            NewsSubjectKind::Bill => (
                r#"
                INSERT INTO bill_news (bill_id, article_id, model)
                SELECT $1, a.id, $3 FROM news_articles a WHERE a.url = ANY($2)
                ON CONFLICT (bill_id, article_id) DO NOTHING
                "#,
                "UPDATE bills SET news_checked_at = $2 WHERE id = $1",
            ),
            NewsSubjectKind::Topic => (
                r#"
                INSERT INTO topic_news (topic_id, article_id, model)
                SELECT $1, a.id, $3 FROM news_articles a WHERE a.url = ANY($2)
                ON CONFLICT (topic_id, article_id) DO NOTHING
                "#,
                "UPDATE topics SET news_checked_at = $2 WHERE id = $1",
            ),
        };
        let mut tx = self.pool.begin().await?;
        if !urls.is_empty() {
            sqlx::query(link)
                .persistent(false)
                .bind(subject.id)
                .bind(urls)
                .bind(model)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(mark)
            .persistent(false)
            .bind(subject.id)
            .bind(checked_at)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn update_member_profile(&self, member_id: Uuid, e: &MemberProfileData) -> Result<()> {
        let positions = serde_json::to_value(&e.positions)?;
        let committees = serde_json::to_value(&e.committees)?;
        sqlx::query(
            r#"
            UPDATE members SET
                photo_url          = COALESCE($1, photo_url),
                biography          = COALESCE($2, biography),
                party              = COALESCE($3, party),
                county             = COALESCE($4, county),
                status             = COALESCE($5, status),
                standing_end       = COALESCE($6, standing_end),
                standing_ended_on  = COALESCE($7, standing_ended_on),
                standing_note      = COALESCE($8, standing_note),
                standing_source_url = COALESCE($9, standing_source_url),
                positions          = COALESCE($10, positions),
                committees         = COALESCE($11, committees),
                speeches_last_year = COALESCE($12, speeches_last_year),
                speeches_total     = COALESCE($13, speeches_total),
                bills_total        = COALESCE($14, bills_total)
            WHERE id = $15
            "#,
        )
        .persistent(false)
        .bind(e.photo_url.as_deref())
        .bind(e.biography.as_deref())
        .bind(e.party.as_deref())
        .bind(e.county.as_deref())
        .bind(e.status.as_deref())
        .bind(e.standing_end.map(|s| s.as_str()))
        .bind(e.standing_ended_on)
        .bind(e.standing_note.as_deref())
        .bind(e.standing_source_url.as_deref())
        .bind(&positions)
        .bind(&committees)
        .bind(e.speeches_last_year.map(|v| v as i32))
        .bind(e.speeches_total.map(|v| v as i32))
        .bind(e.bills_total.map(|v| v as i32))
        .bind(member_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn link_speakers_to_members(&self, parliament: &str) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        let url_linked = Self::link_url_speakers_in_tx(&mut tx).await?;

        // Historical URL-less rows can be disambiguated when every active appearance
        // of that speaker is in the same house and parliament.
        let name_linked = sqlx::query_scalar::<_, i64>(
            r#"
            WITH speaker_houses AS (
                SELECT sp.id AS speaker_id, min(s.house) AS house,
                       min(s.parliament) AS parliament
                FROM speakers sp
                JOIN sitting_speakers ss ON ss.speaker_id = sp.id AND ss.active
                JOIN sittings s ON s.id = ss.sitting_id
                WHERE sp.url IS NULL
                  AND sp.member_id IS NULL
                  AND length(sp.name) > 5
                GROUP BY sp.id
                HAVING count(DISTINCT s.house) = 1
                   AND count(DISTINCT s.parliament) = 1
            ), scored AS (
                SELECT sp.id AS speaker_id, m.id AS member_id,
                       greatest(
                           word_similarity(clean_speaker_name(sp.name), m.name),
                           similarity(clean_speaker_name(sp.name), m.name)
                       )::FLOAT AS score
                FROM speakers sp
                JOIN speaker_houses sh ON sh.speaker_id = sp.id
                JOIN members m ON m.house = sh.house
                              AND m.parliament = sh.parliament
                              AND m.parliament = $1
            ), ranked AS (
                SELECT speaker_id, member_id, score,
                       row_number() OVER (PARTITION BY speaker_id ORDER BY score DESC) AS rank,
                       lead(score) OVER (PARTITION BY speaker_id ORDER BY score DESC) AS next_score
                FROM scored
                WHERE score >= 0.45
            ), updated AS (
                UPDATE speakers sp
                SET member_id = ranked.member_id
                FROM ranked
                WHERE sp.id = ranked.speaker_id
                  AND ranked.rank = 1
                  AND (ranked.next_score IS NULL OR ranked.score > ranked.next_score)
                RETURNING 1
            )
            SELECT count(*)::BIGINT FROM updated
            "#,
        )
        .persistent(false)
        .bind(parliament)
        .fetch_one(&mut *tx)
        .await?;

        // Link NA presiding officers by role. "Hon. Speaker" / "Hon Speaker" are recorded
        // without a URL and won't fuzzy-match because "Speaker" is too generic.
        let role_linked = sqlx::query_scalar::<_, i64>(
            r#"
            WITH updated AS (
                UPDATE speakers sp
                SET    member_id = m.id
                FROM   members m
                WHERE  m.parliament = $1
                  AND  m.house      = 'National Assembly'
                  AND  sp.member_id IS NULL
                  AND  sp.parliament = $1
                  AND  (
                         (m.role = 'Speaker'
                          AND sp.name ~* '^hon\.?\s+speaker$')
                         OR
                         (m.role ILIKE '%deputy speaker%'
                          AND sp.name ~* '^(the|hon\.?)\s+deputy\s+speaker$')
                       )
                  AND  EXISTS (
                         SELECT 1
                         FROM   sitting_speakers ss
                         JOIN   sittings s ON s.id = ss.sitting_id
                         WHERE  ss.speaker_id = sp.id
                           AND  s.house = 'National Assembly'
                       )
                RETURNING 1
            )
            SELECT count(*)::BIGINT FROM updated
            "#,
        )
        .persistent(false)
        .bind(parliament)
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(url_linked + (name_linked + role_linked) as u64)
    }

    async fn link_bill_sponsors_to_members(&self) -> Result<u64> {
        let linked = sqlx::query_scalar::<_, i64>(
            r#"
            WITH updated AS (
                UPDATE bills b
                SET sponsor_id = (
                    SELECT id FROM match_member(b.sponsor, 0.4)
                    ORDER BY score DESC
                    LIMIT 1
                )
                WHERE b.sponsor IS NOT NULL
                  AND b.sponsor_id IS NULL
                RETURNING 1
            )
            SELECT count(*)::BIGINT FROM updated
            "#,
        )
        .persistent(false)
        .fetch_one(&self.pool)
        .await?;
        Ok(linked as u64)
    }

    async fn pending_bill_appearance_summaries(
        &self,
        limit: u32,
    ) -> Result<Vec<PendingBillAppearanceSummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                Option<String>,
                Option<String>,
                String,
                NaiveDate,
                String,
                String,
                serde_json::Value,
            ),
        >(
            r#"
            SELECT bm.id, b.name, b.bill_number, bm.stage, bm.section_title,
                   bm.date, bm.house, s.session_type, s.raw_json
            FROM bill_mentions bm
            JOIN bills b ON b.id = bm.bill_id
            JOIN sittings s ON s.id = bm.sitting_id
            WHERE bm.active AND bm.speech_count > 0
              AND (bm.summary IS NULL OR bm.summary_stale_at IS NOT NULL)
            ORDER BY bm.date DESC
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    id,
                    bill_name,
                    bill_number,
                    stage,
                    section_title,
                    date,
                    house,
                    session_type,
                    raw_json,
                )| {
                    PendingBillAppearanceSummary {
                        bill_mention_id: id,
                        bill_name,
                        bill_number,
                        stage,
                        section_title,
                        date,
                        house,
                        session_type,
                        sitting_raw_json: raw_json,
                    }
                },
            )
            .collect())
    }

    async fn store_bill_appearance_summary(
        &self,
        bill_mention_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE bill_mentions SET
                summary = $1, summary_model = $2,
                summary_input_hash = input_hash,
                summary_generated_at = now(),
                summary_stale_at = NULL
            WHERE id = $3
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(bill_mention_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn pending_bill_journey_summaries(
        &self,
        limit: u32,
    ) -> Result<Vec<PendingBillJourneySummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                Option<String>,
                Option<i32>,
                Option<String>,
                serde_json::Value,
            ),
        >(
            r#"
            SELECT b.id, b.name, b.bill_number, b.year, b.sponsor,
                   json_agg(
                     json_build_object(
                       'date',          bm.date,
                       'house',         bm.house,
                       'stage',         bm.stage,
                       'section_title', bm.section_title,
                       'summary',       bm.summary,
                       'speakers_text', (
                         SELECT string_agg(bms.contributions_text, E'\n\n')
                         FROM bill_mention_speakers bms
                          WHERE bms.bill_mention_id = bm.id
                            AND bms.active
                           AND bms.contributions_text IS NOT NULL
                       )
                     )
                     ORDER BY bm.date
                   ) AS mentions
            FROM bills b
            JOIN bill_mentions bm ON bm.bill_id = b.id
            WHERE bm.active
              AND (b.summary IS NULL OR b.summary_stale_at IS NOT NULL)
            GROUP BY b.id
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .filter_map(|(id, name, number, year, sponsor, mentions_json)| {
                let mentions: Vec<BillMentionContext> =
                    serde_json::from_value(mentions_json).ok()?;
                Some(PendingBillJourneySummary {
                    bill_id: id,
                    bill_name: name,
                    bill_number: number,
                    year,
                    sponsor,
                    mentions,
                })
            })
            .collect())
    }

    async fn store_bill_journey_summary(
        &self,
        bill_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE bills SET
                summary = $1, summary_model = $2,
                summary_input_hash = (
                    SELECT md5(COALESCE(string_agg(
                        bm.id::text || ':' || bm.input_hash, ',' ORDER BY bm.date, bm.id
                    ) FILTER (WHERE bm.active), ''))
                    FROM bill_mentions bm WHERE bm.bill_id = bills.id
                ),
                summary_generated_at = now(),
                summary_stale_at = NULL
            WHERE id = $3
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(bill_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn pending_sitting_summaries(&self, limit: u32) -> Result<Vec<PendingSittingSummary>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                NaiveDate,
                String,
                String,
                Option<String>,
                serde_json::Value,
            ),
        >(
            r#"
            SELECT id, date, house, session_type, summary AS existing_summary, raw_json
            FROM sittings
            WHERE generated_summary IS NULL OR generated_summary_stale_at IS NOT NULL
            ORDER BY date DESC
            LIMIT $1
            "#,
        )
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(id, date, house, session_type, existing_summary, raw_json)| {
                    PendingSittingSummary {
                        sitting_id: id,
                        date,
                        house,
                        session_type,
                        existing_summary,
                        raw_json,
                    }
                },
            )
            .collect())
    }

    async fn store_sitting_generated_summary(
        &self,
        sitting_id: Uuid,
        summary: &str,
        model: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE sittings SET
                generated_summary = $1,
                generated_summary_model = $2,
                generated_summary_input_hash = md5(raw_json::text),
                generated_summary_generated_at = now(),
                generated_summary_stale_at = NULL
            WHERE id = $3
            "#,
        )
        .persistent(false)
        .bind(summary)
        .bind(model)
        .bind(sitting_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn pending_sittings_without_youtube(
        &self,
        limit: u32,
        oldest_first: bool,
    ) -> Result<Vec<PendingSittingYoutube>> {
        let rows = sqlx::query_as::<
            _,
            (
                Uuid,
                NaiveDate,
                String,
                String,
                serde_json::Value,
                bool,
                bool,
                Option<String>,
            ),
        >(&format!(
            r#"
            SELECT id, date, house, session_type, raw_json,
                   youtube_url IS NULL AS needs_link,
                   youtube_transcript IS NULL AS needs_transcript,
                   youtube_url
            FROM sittings
            WHERE (youtube_url IS NULL
                   OR youtube_transcript IS NULL
                   OR NOT EXISTS (SELECT 1 FROM sitting_section_timestamps sst
                                  WHERE sst.sitting_id = sittings.id))
              AND trim(split_part(session_type, '·', 1)) IN ('Morning Sitting', 'Afternoon Sitting')
              AND source = 'https://mzalendo.com'
            ORDER BY date {}
            LIMIT $1
            "#,
            if oldest_first { "ASC" } else { "DESC" },
        ))
        .persistent(false)
        .bind(limit as i32)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    sitting_id,
                    date,
                    house,
                    session_type,
                    raw_json,
                    needs_link,
                    needs_transcript,
                    youtube_url,
                )| {
                    PendingSittingYoutube {
                        sitting_id,
                        date,
                        house,
                        session_type,
                        raw_json,
                        needs_link,
                        needs_transcript,
                        youtube_url,
                    }
                },
            )
            .collect())
    }

    async fn store_sitting_youtube(
        &self,
        sitting_id: Uuid,
        youtube_url: &str,
        youtube_transcript: Option<&str>,
        transcript_segments: &[TranscriptSegment],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;

        sqlx::query(
            r#"
            UPDATE sittings SET
                youtube_url = $2,
                youtube_transcript = COALESCE($3, youtube_transcript),
                youtube_transcript_fetched_at =
                    CASE WHEN $3 IS NOT NULL THEN now()
                         ELSE youtube_transcript_fetched_at END
            WHERE id = $1
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .bind(youtube_url)
        .bind(youtube_transcript)
        .execute(&mut *tx)
        .await?;

        // A fresh fetch is truth: replace the sitting's segments wholesale.
        if !transcript_segments.is_empty() {
            sqlx::query("DELETE FROM sitting_transcript_segments WHERE sitting_id = $1")
                .persistent(false)
                .bind(sitting_id)
                .execute(&mut *tx)
                .await?;

            let start_ms: Vec<i64> = transcript_segments
                .iter()
                .map(|segment| segment.start_ms)
                .collect();
            let text: Vec<&str> = transcript_segments
                .iter()
                .map(|segment| segment.text.as_str())
                .collect();
            sqlx::query(
                r#"
                INSERT INTO sitting_transcript_segments (sitting_id, start_ms, text)
                SELECT $1, s.ms, s.line
                FROM UNNEST($2::bigint[], $3::text[]) AS s(ms, line)
                ON CONFLICT DO NOTHING
                "#,
            )
            .persistent(false)
            .bind(sitting_id)
            .bind(&start_ms)
            .bind(&text)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(())
    }

    async fn get_sitting_transcript_segments(
        &self,
        sitting_id: Uuid,
    ) -> Result<Vec<TranscriptSegment>> {
        let rows = sqlx::query_as::<_, (i64, String)>(
            r#"
            SELECT start_ms, text
            FROM sitting_transcript_segments
            WHERE sitting_id = $1
            ORDER BY start_ms
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(start_ms, text)| TranscriptSegment { start_ms, text })
            .collect())
    }

    async fn store_sitting_section_timestamps(
        &self,
        sitting_id: Uuid,
        anchors: &[SectionAnchor],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM sitting_section_timestamps WHERE sitting_id = $1")
            .persistent(false)
            .bind(sitting_id)
            .execute(&mut *tx)
            .await?;

        let section_types: Vec<&str> = anchors.iter().map(|a| a.section_type.as_str()).collect();
        let subsection_titles: Vec<Option<&str>> = anchors
            .iter()
            .map(|a| a.subsection_title.as_deref())
            .collect();
        let start_ms: Vec<i64> = anchors.iter().map(|a| a.start_ms).collect();
        sqlx::query(
            r#"
            INSERT INTO sitting_section_timestamps
                (sitting_id, section_type, subsection_title, start_ms)
            SELECT $1, s.section_type, s.subsection_title, s.start_ms
            FROM UNNEST($2::text[], $3::text[], $4::bigint[]) AS s(section_type, subsection_title, start_ms)
            "#,
        )
        .persistent(false)
        .bind(sitting_id)
        .bind(&section_types)
        .bind(&subsection_titles)
        .bind(&start_ms)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BILL_DOCUMENT_MIGRATION, BILL_NAME_MIGRATION, BILL_STAGE_MIGRATION,
        DERIVED_RECONCILIATION_MIGRATION, FIND_CANONICAL_MEMBER_SQL,
        FIND_MEMBER_SOURCE_BY_EXTERNAL_KEY_SQL, FIND_MEMBER_SOURCE_BY_URL_SQL,
        INGESTION_RUN_ACCOUNTING_MIGRATION, INSERT_MEMBER_SOURCE_SQL, INSERT_SITTING_SQL,
        MEMBER_COUNTY_MIGRATION, MEMBER_STANDING_MIGRATION, MIGRATIONS, NEWS_MIGRATION,
        SITTING_PARLIAMENT_MIGRATION, SITTING_SECTION_TIMESTAMPS_MIGRATION,
        SITTING_TRANSCRIPT_SEGMENTS_MIGRATION, SITTING_YOUTUBE_TRANSCRIPT_MIGRATION,
        SOURCE_IDENTITY_MIGRATION, SPEAKER_CONTEXT_MIGRATION, UPDATE_CANONICAL_MEMBER_SQL,
        UPDATE_SITTING_SQL,
    };

    #[test]
    fn source_identity_migration_is_in_runtime_migrations() {
        assert!(MIGRATIONS.contains(SOURCE_IDENTITY_MIGRATION));
        let derived_position = MIGRATIONS.find(DERIVED_RECONCILIATION_MIGRATION).unwrap();
        let run_position = MIGRATIONS.find(INGESTION_RUN_ACCOUNTING_MIGRATION).unwrap();
        let parliament_position = MIGRATIONS.find(SITTING_PARLIAMENT_MIGRATION).unwrap();
        let speaker_position = MIGRATIONS.find(SPEAKER_CONTEXT_MIGRATION).unwrap();
        assert!(derived_position < run_position);
        assert!(run_position < parliament_position);
        assert!(parliament_position < speaker_position);
    }

    #[test]
    fn transcript_migrations_are_registered_in_order() {
        assert!(MIGRATIONS.contains(SITTING_YOUTUBE_TRANSCRIPT_MIGRATION));
        assert!(MIGRATIONS.contains(SITTING_TRANSCRIPT_SEGMENTS_MIGRATION));
        assert!(MIGRATIONS.contains(SITTING_SECTION_TIMESTAMPS_MIGRATION));
        assert!(MIGRATIONS.contains(MEMBER_COUNTY_MIGRATION));
        let speaker_position = MIGRATIONS.find(SPEAKER_CONTEXT_MIGRATION).unwrap();
        let youtube_position = MIGRATIONS
            .find(SITTING_YOUTUBE_TRANSCRIPT_MIGRATION)
            .unwrap();
        let segments_position = MIGRATIONS
            .find(SITTING_TRANSCRIPT_SEGMENTS_MIGRATION)
            .unwrap();
        let timestamps_position = MIGRATIONS
            .find(SITTING_SECTION_TIMESTAMPS_MIGRATION)
            .unwrap();
        let county_position = MIGRATIONS.find(MEMBER_COUNTY_MIGRATION).unwrap();
        let standing_position = MIGRATIONS.find(MEMBER_STANDING_MIGRATION).unwrap();
        let bill_stage_position = MIGRATIONS.find(BILL_STAGE_MIGRATION).unwrap();
        assert!(speaker_position < youtube_position);
        assert!(youtube_position < segments_position);
        assert!(segments_position < timestamps_position);
        assert!(timestamps_position < county_position);
        assert!(county_position < standing_position);
        assert!(standing_position < bill_stage_position);
        let bill_document_position = MIGRATIONS.find(BILL_DOCUMENT_MIGRATION).unwrap();
        assert!(bill_stage_position < bill_document_position);
        let bill_name_position = MIGRATIONS.find(BILL_NAME_MIGRATION).unwrap();
        assert!(bill_document_position < bill_name_position);
        let news_position = MIGRATIONS.find(NEWS_MIGRATION).unwrap();
        assert!(bill_name_position < news_position);
        assert!(MIGRATIONS.ends_with(NEWS_MIGRATION));
    }

    #[test]
    fn derived_migration_is_additive_and_backfills_hashes() {
        for table in [
            "sitting_speakers",
            "bill_mentions",
            "bill_mention_speakers",
            "topics",
            "topic_speakers",
        ] {
            assert!(
                DERIVED_RECONCILIATION_MIGRATION.contains(&format!("ALTER TABLE {table}")),
                "missing lifecycle metadata for {table}"
            );
        }
        for column in ["active", "first_seen_at", "last_seen_at", "input_hash"] {
            assert!(DERIVED_RECONCILIATION_MIGRATION.contains(column));
        }
        assert!(!DERIVED_RECONCILIATION_MIGRATION.contains("DELETE FROM"));
        assert!(DERIVED_RECONCILIATION_MIGRATION.contains("md5(speech_count::text"));
        assert!(DERIVED_RECONCILIATION_MIGRATION.contains("summary_input_hash"));
    }

    #[test]
    fn source_identity_migration_covers_required_tables_and_summary_lifecycle() {
        for table in [
            "data_sources",
            "ingestion_runs",
            "sitting_sources",
            "member_sources",
        ] {
            assert!(
                SOURCE_IDENTITY_MIGRATION.contains(&format!("CREATE TABLE IF NOT EXISTS {table}")),
                "missing idempotent creation for {table}"
            );
        }

        for table in [
            "sittings",
            "bills",
            "bill_mentions",
            "bill_mention_speakers",
            "topics",
            "topic_speakers",
        ] {
            let alter = format!("ALTER TABLE {table}");
            assert!(
                SOURCE_IDENTITY_MIGRATION.contains(&alter),
                "missing summary lifecycle metadata for {table}"
            );
        }

        assert!(SOURCE_IDENTITY_MIGRATION.contains("'mzalendo-current'"));
        assert!(SOURCE_IDENTITY_MIGRATION.contains("'mzalendo-archive'"));
        assert!(SOURCE_IDENTITY_MIGRATION.contains("INSERT INTO member_sources"));
        assert!(SOURCE_IDENTITY_MIGRATION.contains("external_key, source_url, normalized_url"));
        assert!(SOURCE_IDENTITY_MIGRATION.contains("ON CONFLICT DO NOTHING"));
    }

    #[test]
    fn canonical_sitting_updates_do_not_overwrite_derived_or_lifecycle_data() {
        for protected_column in [
            "embedding",
            "generated_summary_prompt_version",
            "generated_summary_generated_at",
            "ingested_at",
        ] {
            assert!(
                !UPDATE_SITTING_SQL.contains(protected_column),
                "canonical update touches {protected_column}"
            );
            assert!(
                !INSERT_SITTING_SQL.contains(protected_column),
                "legacy URL conflict update touches {protected_column}"
            );
        }

        assert!(!UPDATE_SITTING_SQL.contains("generated_summary ="));
        assert!(!UPDATE_SITTING_SQL.contains("generated_summary_model ="));
        assert!(!UPDATE_SITTING_SQL.contains("generated_summary_input_hash ="));
        assert!(!INSERT_SITTING_SQL.contains("generated_summary ="));
        assert!(!INSERT_SITTING_SQL.contains("generated_summary_model ="));
        assert!(!INSERT_SITTING_SQL.contains("generated_summary_input_hash ="));
        assert!(UPDATE_SITTING_SQL.contains("WHERE id = $6"));
        assert!(UPDATE_SITTING_SQL.contains("generated_summary_input_hash IS DISTINCT FROM"));
        assert!(UPDATE_SITTING_SQL.contains("COALESCE(generated_summary_stale_at, now())"));
        assert!(INSERT_SITTING_SQL.contains("ON CONFLICT (url) DO UPDATE"));
    }

    #[test]
    fn member_resolution_sql_uses_source_aliases_and_a_unique_strict_fallback() {
        assert!(FIND_MEMBER_SOURCE_BY_EXTERNAL_KEY_SQL.contains("member_sources"));
        assert!(FIND_MEMBER_SOURCE_BY_EXTERNAL_KEY_SQL.contains("data_source_id = $1"));
        assert!(FIND_MEMBER_SOURCE_BY_EXTERNAL_KEY_SQL.contains("external_key = $2"));
        assert!(FIND_MEMBER_SOURCE_BY_URL_SQL.contains("normalized_url = $2"));

        for predicate in [
            "lower(regexp_replace(btrim(name), '\\s+', ' ', 'g')) = $1",
            "house = $2",
            "parliament = $3",
            "constituency IS NOT DISTINCT FROM $4",
            "LIMIT 2",
        ] {
            assert!(
                FIND_CANONICAL_MEMBER_SQL.contains(predicate),
                "missing conservative member predicate: {predicate}"
            );
        }
        assert!(!FIND_CANONICAL_MEMBER_SQL.contains("similarity"));
        assert!(INSERT_MEMBER_SOURCE_SQL.contains("member_sources"));
    }

    #[test]
    fn member_match_updates_preserve_uuid_url_and_profile_enrichment() {
        assert!(UPDATE_CANONICAL_MEMBER_SQL.contains("WHERE id = $5"));
        for protected_column in [
            "url",
            "photo_url",
            "biography",
            "party",
            "positions",
            "committees",
            "speeches_last_year",
            "speeches_total",
            "bills_total",
        ] {
            assert!(
                !UPDATE_CANONICAL_MEMBER_SQL.contains(protected_column),
                "member match update touches {protected_column}"
            );
        }
    }
}
