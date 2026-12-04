use chrono::{NaiveDate, Timelike};
use clap::{Args, Parser, Subcommand, ValueEnum};
use futures::future;
use msingi::HansardScraper;
use msingi_ingest::{
    DataStore, IngestPipeline,
    enricher::{
        ChatCompletionsSummarizer,
        guard::{BatchGuard, StopReason},
        prompts,
    },
    metrics::{MetricsSink, NoopSink, prometheus::PrometheusPushSink},
    postgres::PostgresStore,
    summarize::{Summarizer, SummaryContext},
};
use std::sync::Arc;
use std::{fmt::Display, process};

#[derive(Parser)]
#[command(
    name = "msingi-pipeline",
    about = "msingi data pipeline for ingesting and enriching hansard data"
)]
struct Cli {
    #[arg(
        long,
        default_value = "postgres://msingi:msingi@localhost:5432/msingi",
        env = "DATABASE_URL",
        help = "PostgreSQL connection string"
    )]
    database_url: String,

    /// Prometheus pushgateway URL. When set, pipeline metrics are pushed after
    /// each batch. Omitting this flag disables metrics; ingestion is unaffected.
    #[arg(long, env = "METRICS_URL")]
    metrics_url: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Scrape and store parliamentary sittings and members
    Ingest(IngestCmd),
    /// Generate AI summaries for bills, topics, and sittings
    Enrich(EnrichCmd),
}

#[derive(Args)]
struct IngestCmd {
    /// Only ingest sittings from this date (YYYY-MM-DD)
    #[arg(long, value_parser = parse_date)]
    start_date: Option<NaiveDate>,

    /// Only ingest sittings up to this date (YYYY-MM-DD)
    #[arg(long, value_parser = parse_date)]
    end_date: Option<NaiveDate>,

    /// Number of concurrent scrape requests
    #[arg(long, default_value_t = 4)]
    concurrency: usize,

    /// Parliament session to import members from
    #[arg(long, default_value = "13th-parliament")]
    parliament: String,

    /// Skip scraping sittings
    #[arg(long)]
    skip_sittings: bool,

    /// Skip importing members
    #[arg(long)]
    skip_members: bool,

    /// Fetch individual member profile pages (photos, bio, party, committees)
    #[arg(long)]
    import_profiles: bool,

    /// Scrape, resolve, and report outcomes without canonical or derived writes
    #[arg(long)]
    dry_run: bool,

    /// Re-fetch and transactionally reconcile sittings already in the database
    #[arg(long)]
    refresh_existing: bool,
}

impl IngestCmd {
    async fn run(&self, pipeline: &IngestPipeline<PostgresStore>) {
        if !self.skip_sittings {
            let stats = match (self.start_date, self.end_date) {
                (None, None) => {
                    log::info!(
                        "Ingesting all current sittings (concurrency={})",
                        self.concurrency
                    );
                    pipeline
                        .ingest_all_sittings(&self.parliament, self.concurrency)
                        .await
                }
                (start, end) => {
                    let bound =
                        |d: Option<NaiveDate>| d.map_or("open".to_string(), |d| d.to_string());
                    log::info!(
                        "Ingesting range {} to {} (concurrency={})",
                        bound(start),
                        bound(end),
                        self.concurrency
                    );
                    pipeline
                        .ingest_sittings_in_range(start, end, &self.parliament, self.concurrency)
                        .await
                }
            }
            .unwrap_or_else(|e| {
                log::error!("Pipeline error: {e}");
                process::exit(1);
            });
            log::info!("Sittings: {stats}");
        } else {
            log::info!("Sittings ingest skipped");
        }

        if !self.skip_members {
            let linked = pipeline
                .ingest_members(&self.parliament)
                .await
                .unwrap_or_else(|e| {
                    log::error!("Member import error: {e}");
                    process::exit(1);
                });
            log::info!("Members: {linked} speaker-member links created");
        }

        if self.import_profiles {
            let updated = pipeline
                .ingest_member_profiles(self.concurrency)
                .await
                .unwrap_or_else(|e| {
                    log::error!("Member profile import error: {e}");
                    process::exit(1);
                });
            log::info!("Member profiles: {updated} updated");
        }
    }
}

#[derive(Args)]
struct EnrichCmd {
    /// What to summarise
    target: EnrichTarget,

    /// Chat-completions provider base URL (LM Studio, OpenRouter, OpenAI,
    /// Groq, OpenCode Go, …). See docs/enrichment.md for endpoint shapes.
    #[arg(long, default_value = "http://127.0.0.1:1234")]
    llm_url: String,

    /// Model identifier(s) as the provider names them. Comma-separated for
    /// an automatic fallback order, e.g. "a,b" tries a, then b when a fails
    #[arg(long, default_value = "google/gemma-4-e4b")]
    model: String,

    /// API key for the provider. Optional: local servers (LM Studio) need none.
    #[arg(long, env = "LLM_API_KEY")]
    api_key: Option<String>,

    /// Last-resort provider base URL, tried only after the primary provider's
    /// whole model chain fails. Requires --fallback-model; the key is only
    /// needed for endpoints that demand one.
    #[arg(long, env = "LLM_FALLBACK_URL")]
    fallback_llm_url: Option<String>,

    /// Model identifier(s) for the fallback provider
    #[arg(long, env = "LLM_FALLBACK_MODEL")]
    fallback_model: Option<String>,

    /// API key for the fallback provider (env: LLM_FALLBACK_API_KEY)
    #[arg(long, env = "LLM_FALLBACK_API_KEY")]
    fallback_api_key: Option<String>,

    /// Sampling temperature
    #[arg(long, default_value_t = 0.3)]
    temperature: f32,

    /// Walk the youtube backlog oldest-first instead of newest-first, so two
    /// runs can cover it from both ends. One-off for the November 2026
    /// backfill; the nightly cron only ever needs newest-first.
    #[arg(long)]
    oldest_first: bool,

    /// Number of items to fetch per DB query
    #[arg(long, default_value_t = 10)]
    batch: u32,

    /// Number of concurrent LLM requests
    #[arg(long, default_value_t = 4)]
    concurrency: usize,

    /// Stop each summary target after this many minutes; what is left stays
    /// pending for the next run. Keeps one large backlog from using the whole
    /// nightly job. Unset means no limit.
    #[arg(long, env = "ENRICH_TIME_BUDGET_MINS")]
    time_budget_mins: Option<u64>,

    /// Set when a target stopped early on a failing provider or database,
    /// so the run exits non-zero.
    #[arg(skip)]
    target_failed: std::sync::atomic::AtomicBool,

    /// Most bills and topics the news target matches in one run. Only those
    /// with matching stories cost a model call.
    #[arg(long, default_value_t = 300)]
    news_limit: u32,

    /// Read and plan, but write nothing. Supported by standings, bill-stages,
    /// bill-documents, bill-names, news-feeds and news.
    #[arg(long)]
    dry_run: bool,
}

impl EnrichCmd {
    /// Run a target's pending query, retrying once. A database error must not
    /// read as "nothing pending": that is how a flaky pooler connection once
    /// ended targets early every night with a green run. A second failure
    /// stops the target and makes the run exit non-zero.
    async fn fetch_pending<T, F, Fut>(&self, target: &str, fetch: F) -> Option<Vec<T>>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = msingi_ingest::Result<Vec<T>>>,
    {
        match fetch().await {
            Ok(rows) => return Some(rows),
            Err(error) => log::warn!("{target}: pending query failed, retrying: {error}"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        match fetch().await {
            Ok(rows) => Some(rows),
            Err(error) => {
                self.target_failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                log::error!("{target}: stopping, pending query failed twice: {error}");
                None
            }
        }
    }

    fn time_budget(&self) -> Option<std::time::Duration> {
        self.time_budget_mins
            .map(|mins| std::time::Duration::from_secs(mins * 60))
    }

    /// Log why a summary loop stopped early, and remember a failing provider
    /// so the run exits non-zero.
    fn stopped_early(&self, target: &str, reason: &StopReason) {
        match reason {
            StopReason::ProviderFailing { .. } => {
                self.target_failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                log::error!("{target}: stopping, {reason}");
            }
            StopReason::BudgetUsed { .. } => log::warn!("{target}: stopping, {reason}"),
        }
    }

    /// Build the summarizer: the primary provider, plus the fallback provider
    /// when it is fully configured. A partial fallback configuration is
    /// warned about and ignored rather than silently misrouting.
    fn summarizer(&self) -> ChatCompletionsSummarizer {
        let mut summarizer = ChatCompletionsSummarizer::new(
            &self.llm_url,
            &self.model,
            self.temperature,
            self.api_key.as_deref(),
        );
        match (&self.fallback_llm_url, &self.fallback_model) {
            (Some(url), Some(model)) => {
                summarizer =
                    summarizer.with_fallback_provider(url, model, self.fallback_api_key.as_deref());
            }
            (None, None) => {}
            _ => log::warn!(
                "ignoring partial fallback configuration: --fallback-llm-url and \
                 --fallback-model must be set together"
            ),
        }
        summarizer
    }

    async fn run(&self, pipeline: &IngestPipeline<PostgresStore>) {
        let store = pipeline.store();
        let summarizer = pipeline.summarizer.as_deref().unwrap_or_else(|| {
            log::error!("No summarizer configured");
            process::exit(1);
        });
        let noop = NoopSink;
        let metrics: &dyn MetricsSink = pipeline.metrics.as_deref().unwrap_or(&noop);

        log::info!(
            "target={} batch={} concurrency={} model={}",
            self.target,
            self.batch,
            self.concurrency,
            self.model
        );

        match self.target {
            EnrichTarget::BillMentions => self.run_bill_mentions(store, summarizer, metrics).await,
            EnrichTarget::BillJourneys => self.run_bill_journeys(store, summarizer, metrics).await,
            EnrichTarget::BillSpeakers => self.run_bill_speakers(store, summarizer, metrics).await,
            EnrichTarget::Topics => self.run_topics(store, summarizer, metrics).await,
            EnrichTarget::TopicSpeakers => {
                self.run_topic_speakers(store, summarizer, metrics).await
            }
            EnrichTarget::Sittings => self.run_sittings(store, summarizer, metrics).await,
            EnrichTarget::Youtube => self.run_youtube(store, metrics).await,
            EnrichTarget::Standings => self.run_standings(pipeline).await,
            EnrichTarget::BillStages => self.run_bill_stages(pipeline).await,
            EnrichTarget::BillDocuments => self.run_bill_documents(pipeline).await,
            EnrichTarget::BillNames => self.run_bill_names(pipeline).await,
            EnrichTarget::NewsFeeds => {
                if !self.collect_news_feeds(store, metrics).await {
                    process::exit(1);
                }
            }
            EnrichTarget::News => self.run_news(store, summarizer, metrics).await,
        }
        if self
            .target_failed
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            process::exit(1);
        }
    }

    async fn run_bill_mentions(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        let mut total = 0u64;
        let mut guard = BatchGuard::new(self.time_budget());
        loop {
            let Some(pending) = self
                .fetch_pending("bill-mentions", || {
                    store.pending_bill_appearance_summaries(self.batch)
                })
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let written_before = total;
            for chunk in pending.chunks(self.concurrency) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|p| async move {
                        log::info!("bill-mention start: {}", p.bill_name);
                        let prompt = prompts::bill_appearance_prompt(p);
                        (
                            p.bill_mention_id,
                            &p.bill_name,
                            summarizer.summarize(&prompt).await,
                        )
                    })
                    .collect();
                for (id, name, result) in future::join_all(tasks).await {
                    match result {
                        Ok(s) => {
                            store
                                .store_bill_appearance_summary(id, &s, &self.model)
                                .await
                                .ok();
                            total += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "bill-mentions"), ("model", &self.model)],
                            );
                            log::info!("bill-mention done: {name}");
                        }
                        Err(e) => {
                            metrics.counter("summary_failures", 1, &[("target", "bill-mentions")]);
                            log::warn!("bill-mention failed ({name}): {e}");
                        }
                    }
                }
            }
            metrics.gauge("summaries_pending", 0.0, &[("target", "bill-mentions")]);
            metrics.flush().await;
            log::info!("bill-mentions: {total} done so far");
            if let Some(reason) = guard.after_batch(total - written_before) {
                self.stopped_early("bill-mentions", &reason);
                break;
            }
        }
        log::info!("bill-mentions complete: {total} summaries written");
    }

    async fn run_bill_journeys(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        let mut total = 0u64;
        let mut guard = BatchGuard::new(self.time_budget());
        loop {
            let Some(pending) = self
                .fetch_pending("bill-journeys", || {
                    store.pending_bill_journey_summaries(self.batch)
                })
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let written_before = total;
            for chunk in pending.chunks(self.concurrency) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|p| async move {
                        log::info!("bill-journey start: {}", p.bill_name);
                        let prompt = prompts::bill_journey_prompt(p);
                        (p.bill_id, &p.bill_name, summarizer.summarize(&prompt).await)
                    })
                    .collect();
                for (id, name, result) in future::join_all(tasks).await {
                    match result {
                        Ok(s) => {
                            store
                                .store_bill_journey_summary(id, &s, &self.model)
                                .await
                                .ok();
                            total += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "bill-journeys"), ("model", &self.model)],
                            );
                            log::info!("bill-journey done: {name}");
                        }
                        Err(e) => {
                            metrics.counter("summary_failures", 1, &[("target", "bill-journeys")]);
                            log::warn!("bill-journey failed ({name}): {e}");
                        }
                    }
                }
            }
            metrics.flush().await;
            log::info!("bill-journeys: {total} done so far");
            if let Some(reason) = guard.after_batch(total - written_before) {
                self.stopped_early("bill-journeys", &reason);
                break;
            }
        }
        log::info!("bill-journeys complete: {total} summaries written");
    }

    async fn run_bill_speakers(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        let mut total = 0u64;
        let mut guard = BatchGuard::new(self.time_budget());
        loop {
            let Some(pending) = self
                .fetch_pending("bill-speakers", || store.pending_bill_summaries(self.batch))
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let written_before = total;
            for chunk in pending.chunks(self.concurrency) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|p| {
                        let ctx = SummaryContext {
                            member_name: p.member_name.clone().unwrap_or_else(|| "Unknown".into()),
                            title: p.bill_name.clone(),
                            item_type: "bill".into(),
                            stage: p.stage.clone(),
                            date: p.date,
                            house: p.house.clone(),
                        };
                        let prompt =
                            prompts::member_contribution_prompt(&ctx, &p.contributions_text);
                        async move {
                            (
                                p.bill_mention_id,
                                p.speaker_id,
                                summarizer.summarize(&prompt).await,
                            )
                        }
                    })
                    .collect();
                for (mention_id, speaker_id, result) in future::join_all(tasks).await {
                    match result {
                        Ok(s) => {
                            store
                                .store_bill_mention_summary(mention_id, speaker_id, &s, &self.model)
                                .await
                                .ok();
                            total += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "bill-speakers"), ("model", &self.model)],
                            );
                        }
                        Err(e) => {
                            metrics.counter("summary_failures", 1, &[("target", "bill-speakers")]);
                            log::warn!("bill-speaker summary failed: {e}");
                        }
                    }
                }
            }
            metrics.flush().await;
            log::info!("bill-speakers: {total} done so far");
            if let Some(reason) = guard.after_batch(total - written_before) {
                self.stopped_early("bill-speakers", &reason);
                break;
            }
        }
        log::info!("bill-speakers complete: {total} summaries written");
    }

    async fn run_topics(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        let mut total = 0u64;
        let mut guard = BatchGuard::new(self.time_budget());
        loop {
            let Some(pending) = self
                .fetch_pending("topics", || {
                    store.pending_topic_appearance_summaries(self.batch)
                })
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let written_before = total;
            for chunk in pending.chunks(self.concurrency) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|p| async move {
                        log::info!("topic start: {}", p.title);
                        let prompt = prompts::topic_appearance_prompt(p);
                        (p.topic_id, &p.title, summarizer.summarize(&prompt).await)
                    })
                    .collect();
                for (id, title, result) in future::join_all(tasks).await {
                    match result {
                        Ok(s) => {
                            store
                                .store_topic_appearance_summary(id, &s, &self.model)
                                .await
                                .ok();
                            total += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "topics"), ("model", &self.model)],
                            );
                            log::info!("topic done: {title}");
                        }
                        Err(e) => {
                            metrics.counter("summary_failures", 1, &[("target", "topics")]);
                            log::warn!("topic failed ({title}): {e}");
                        }
                    }
                }
            }
            metrics.flush().await;
            log::info!("topics: {total} done so far");
            if let Some(reason) = guard.after_batch(total - written_before) {
                self.stopped_early("topics", &reason);
                break;
            }
        }
        log::info!("topics complete: {total} summaries written");
    }

    async fn run_topic_speakers(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        let mut total = 0u64;
        let mut guard = BatchGuard::new(self.time_budget());
        loop {
            let Some(pending) = self
                .fetch_pending("topic-speakers", || {
                    store.pending_topic_summaries(self.batch)
                })
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let written_before = total;
            for chunk in pending.chunks(self.concurrency) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|p| {
                        let ctx = SummaryContext {
                            member_name: p.member_name.clone().unwrap_or_else(|| "Unknown".into()),
                            title: p.topic_title.clone(),
                            item_type: "topic".into(),
                            stage: None,
                            date: p.date,
                            house: p.house.clone(),
                        };
                        let prompt =
                            prompts::member_contribution_prompt(&ctx, &p.contributions_text);
                        async move {
                            (
                                p.topic_id,
                                p.speaker_id,
                                summarizer.summarize(&prompt).await,
                            )
                        }
                    })
                    .collect();
                for (topic_id, speaker_id, result) in future::join_all(tasks).await {
                    match result {
                        Ok(s) => {
                            store
                                .store_topic_summary(topic_id, speaker_id, &s, &self.model)
                                .await
                                .ok();
                            total += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "topic-speakers"), ("model", &self.model)],
                            );
                        }
                        Err(e) => {
                            metrics.counter("summary_failures", 1, &[("target", "topic-speakers")]);
                            log::warn!("topic-speaker summary failed: {e}");
                        }
                    }
                }
            }
            metrics.flush().await;
            log::info!("topic-speakers: {total} done so far");
            if let Some(reason) = guard.after_batch(total - written_before) {
                self.stopped_early("topic-speakers", &reason);
                break;
            }
        }
        log::info!("topic-speakers complete: {total} summaries written");
    }

    /// Link sittings to their archived Parliament live streams on YouTube,
    /// store the streams' auto-generated transcripts, and align the official
    /// transcript sections against the caption timeline. No LLM involved.
    async fn run_youtube(&self, store: &PostgresStore, metrics: &dyn MetricsSink) {
        use msingi_ingest::youtube;

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .unwrap_or_else(|e| {
                log::error!("youtube: failed to build HTTP client: {e}");
                process::exit(1);
            });

        // Single pass, most recent first. The channel page only carries
        // recent streams, so older sittings stay pending forever; looping
        // until the pending list empties would never terminate.
        const PENDING_CAP: u32 = 500;

        // Politeness towards YouTube: bot walls (Google /sorry captchas,
        // yt-dlp "Sign in to confirm you're not a bot") kick in once a
        // batch hammers watch pages and subtitle endpoints back to back.
        // The youtube target is a nightly batch; throughput does not matter,
        // not tripping the wall does.
        const YOUTUBE_REQUEST_SPACING: std::time::Duration = std::time::Duration::from_millis(2000);
        const YOUTUBE_FAILURE_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);
        let Some(pending) = self
            .fetch_pending("youtube", || {
                store.pending_sittings_without_youtube(PENDING_CAP, self.oldest_first)
            })
            .await
        else {
            return;
        };
        log::info!(
            "youtube: {} pending sittings scanned ({})",
            pending.len(),
            if self.oldest_first {
                "oldest-first"
            } else {
                "newest-first"
            }
        );

        // The channel scrape is only needed for sittings still missing
        // their stream link; transcript fetches and alignment reuse the
        // stored URL.
        let mut index = std::collections::HashMap::new();
        if pending.iter().any(|sitting| sitting.needs_link) {
            log::info!("youtube: scraping the parliament channel's archived streams");
            match youtube::stream::scrape_channel(&client).await {
                Ok(streams) => {
                    log::info!("youtube: {} archived streams scraped", streams.len());
                    index = youtube::matcher::index_streams(&streams);
                    log::info!("youtube: {} streams matched to sitting keys", index.len());
                }
                Err(error) => {
                    log::error!("youtube: channel scrape failed: {error}");
                    metrics.counter("youtube_failures", 1, &[("stage", "channel_scrape")]);
                }
            }
        }

        let mut linked = 0u64;
        let mut transcripts = 0u64;
        let mut aligned = 0u64;
        let mut no_match = 0u64;
        let mut unverified = 0u64;
        let mut failed = 0u64;
        // Circuit breaker: once YouTube raises a bot wall, every request
        // fails and hammering it only entrenches the block. Give up after a
        // run of consecutive failures and let the next scheduled run retry.
        let mut consecutive_failures = 0u32;
        const FAILURE_BREAK: u32 = 10;
        for sitting in &pending {
            let Some(key) = youtube::matcher::SittingKey::from_row(
                &sitting.house,
                sitting.date,
                &sitting.session_type,
            ) else {
                no_match += 1;
                continue;
            };

            // Resolve the stream URL: match and gate when the link is
            // missing, otherwise the stored URL.
            let watch_url: String = if sitting.needs_link {
                let Some(stream) = index.get(&key) else {
                    no_match += 1;
                    continue;
                };
                // Deterministic gate: the title match only proposed this
                // candidate. Store the link only if the stream's exact
                // live start timestamp agrees with the sitting's date and
                // morning/afternoon session (East Africa Time, UTC+3).
                // YouTube rate-limits aggressive scraping with bot walls, so
                // space the watch-page fetches and cool down after failures.
                tokio::time::sleep(YOUTUBE_REQUEST_SPACING).await;
                let watch_result = youtube::watch::live_broadcast_start(&client, &stream.video_id)
                    .await
                    .inspect_err(|e| {
                        failed += 1;
                        log::warn!("youtube: watch page failed for {}: {e}", stream.video_id);
                    });
                if watch_result.is_err() {
                    consecutive_failures += 1;
                    if consecutive_failures >= FAILURE_BREAK {
                        log::error!(
                            "youtube: {consecutive_failures} consecutive failures — \
                             YouTube has likely raised a bot wall. Stopping this run; \
                             the next scheduled run retries."
                        );
                        break;
                    }
                    tokio::time::sleep(YOUTUBE_FAILURE_COOLDOWN).await;
                } else {
                    consecutive_failures = 0;
                }
                let Some(start) = watch_result.ok().flatten() else {
                    unverified += 1;
                    continue;
                };
                let eat = start.with_timezone(&chrono::Utc) + chrono::Duration::hours(3);
                let started_session = if eat.hour() < 12 {
                    "Morning Sitting"
                } else {
                    "Afternoon Sitting"
                };
                if eat.date_naive() != key.date || started_session != key.session_type {
                    log::warn!(
                        "youtube: skipping {} {} — title matched but the stream started {} EAT ({})",
                        key.date,
                        key.session_type,
                        eat.format("%Y-%m-%d %H:%M"),
                        stream.watch_url()
                    );
                    unverified += 1;
                    continue;
                }
                log::info!(
                    "youtube: {} {} {} → {}",
                    key.date,
                    key.house,
                    key.session_type,
                    stream.watch_url()
                );
                stream.watch_url()
            } else if let Some(url) = &sitting.youtube_url {
                url.clone()
            } else {
                continue;
            };

            // Transcript: fetch when the link or the transcript itself is
            // missing; otherwise reuse the stored segments.
            let segments: Option<Vec<youtube::TranscriptSegment>> = if sitting.needs_link
                || sitting.needs_transcript
            {
                tokio::time::sleep(YOUTUBE_REQUEST_SPACING).await;
                let fetched = match youtube::transcript::fetch_transcript(&watch_url).await {
                    Ok(segments) => {
                        consecutive_failures = 0;
                        segments
                    }
                    Err(error) => {
                        metrics.counter("youtube_failures", 1, &[("stage", "transcript")]);
                        log::warn!("youtube: transcript failed for {watch_url}: {error}");
                        failed += 1;
                        consecutive_failures += 1;
                        if consecutive_failures >= FAILURE_BREAK {
                            log::error!(
                                "youtube: {consecutive_failures} consecutive failures — \
                                 YouTube has likely raised a bot wall. Stopping this run; \
                                 the next scheduled run retries."
                            );
                            break;
                        }
                        tokio::time::sleep(YOUTUBE_FAILURE_COOLDOWN).await;
                        // The link always lands, even transcriptless:
                        // the sitting stays pending and the transcript
                        // is retried on a later run.
                        if sitting.needs_link
                            && store
                                .store_sitting_youtube(sitting.sitting_id, &watch_url, None, &[])
                                .await
                                .is_ok()
                        {
                            linked += 1;
                        }
                        continue;
                    }
                };
                if fetched.is_some() {
                    transcripts += 1;
                }
                let transcript_text = fetched
                    .as_ref()
                    .map(|segments| youtube::transcript::segments_text(segments));
                if let Err(error) = store
                    .store_sitting_youtube(
                        sitting.sitting_id,
                        &watch_url,
                        transcript_text.as_deref(),
                        fetched.as_deref().unwrap_or_default(),
                    )
                    .await
                {
                    metrics.counter("youtube_failures", 1, &[("stage", "store")]);
                    log::error!(
                        "youtube: store failed for sitting {}: {error}",
                        sitting.sitting_id
                    );
                    failed += 1;
                    continue;
                }
                if sitting.needs_link {
                    linked += 1;
                }
                fetched
            } else {
                match store
                    .get_sitting_transcript_segments(sitting.sitting_id)
                    .await
                {
                    Ok(segments) => (segments.len() > 1).then_some(segments),
                    Err(error) => {
                        log::warn!(
                            "youtube: segment load failed for sitting {}: {error}",
                            sitting.sitting_id
                        );
                        failed += 1;
                        None
                    }
                }
            };

            // Align the official sections against whatever segments we
            // hold, and replace the sitting's section timestamps.
            let Some(segments) = segments.filter(|segments| segments.len() > 1) else {
                continue;
            };
            let Ok(parsed) =
                serde_json::from_value::<msingi::HansardSitting>(sitting.raw_json.clone())
            else {
                failed += 1;
                continue;
            };
            let anchors = youtube::align::align_sitting(&parsed, &segments);
            if anchors.is_empty() {
                log::warn!(
                    "youtube: no section boundaries aligned for {} {}",
                    key.date,
                    key.session_type
                );
                continue;
            }
            if let Err(error) = store
                .store_sitting_section_timestamps(sitting.sitting_id, &anchors)
                .await
            {
                metrics.counter("youtube_failures", 1, &[("stage", "alignment_store")]);
                log::error!(
                    "youtube: alignment store failed for sitting {}: {error}",
                    sitting.sitting_id
                );
                failed += 1;
                continue;
            }
            aligned += anchors.len() as u64;
            log::info!(
                "youtube: {} {} — {} section timestamps aligned",
                key.date,
                key.house,
                anchors.len()
            );
        }
        metrics.counter("youtube_streams_linked", linked, &[("target", "youtube")]);
        metrics.counter(
            "youtube_transcripts_fetched",
            transcripts,
            &[("target", "youtube")],
        );
        metrics.counter(
            "youtube_section_timestamps_aligned",
            aligned,
            &[("target", "youtube")],
        );
        metrics.counter("youtube_no_match", no_match, &[("target", "youtube")]);
        metrics.counter("youtube_unverified", unverified, &[("target", "youtube")]);
        metrics.counter("youtube_failures", failed, &[("target", "youtube")]);
        metrics.flush().await;
        log::info!(
            "youtube: {linked} linked, {transcripts} transcripts, {aligned} section timestamps, \
             {no_match} without a stream, {unverified} unverified, {failed} failed, {} pending scanned",
            pending.len()
        );
    }

    async fn run_sittings(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        let mut total = 0u64;
        let mut guard = BatchGuard::new(self.time_budget());
        loop {
            let Some(pending) = self
                .fetch_pending("sittings", || store.pending_sitting_summaries(self.batch))
                .await
            else {
                break;
            };
            if pending.is_empty() {
                break;
            }
            let written_before = total;
            let eff = self.concurrency.min(2);
            for chunk in pending.chunks(eff) {
                let tasks: Vec<_> = chunk
                    .iter()
                    .map(|p| async move {
                        log::info!("sitting start: {} {}", p.date, p.house);
                        let prompt = prompts::sitting_prompt(p);
                        (
                            p.sitting_id,
                            p.date,
                            &p.house,
                            summarizer.summarize(&prompt).await,
                        )
                    })
                    .collect();
                for (id, date, house, result) in future::join_all(tasks).await {
                    match result {
                        Ok(s) => {
                            store
                                .store_sitting_generated_summary(id, &s, &self.model)
                                .await
                                .ok();
                            total += 1;
                            metrics.counter(
                                "summaries_written",
                                1,
                                &[("target", "sittings"), ("model", &self.model)],
                            );
                            log::info!("sitting done: {date} {house}");
                        }
                        Err(e) => {
                            metrics.counter("summary_failures", 1, &[("target", "sittings")]);
                            log::warn!("sitting failed ({date} {house}): {e}");
                        }
                    }
                }
            }
            metrics.flush().await;
            log::info!("sittings: {total} done so far");
            if let Some(reason) = guard.after_batch(total - written_before) {
                self.stopped_early("sittings", &reason);
                break;
            }
        }
        log::info!("sittings complete: {total} summaries written");
    }

    /// Refresh member standing facts from profile pages. Needs no LLM; the
    /// facts come straight from the markup.
    async fn run_standings(&self, pipeline: &IngestPipeline<PostgresStore>) {
        match pipeline.ingest_member_standings(self.concurrency).await {
            Ok(ended) => log::info!("standings: {ended} member(s) recorded as no longer serving"),
            Err(error) => log::error!("standings failed: {error}"),
        }
    }

    /// Refresh bill stages from the bill tracker: signed into law, passed,
    /// withdrawn, or still in the House. Needs no LLM.
    async fn run_bill_stages(&self, pipeline: &IngestPipeline<PostgresStore>) {
        match pipeline.ingest_bill_stages(self.concurrency).await {
            Ok(refreshed) => log::info!("bill stages: {refreshed} bill(s) refreshed"),
            Err(error) => log::error!("bill stages failed: {error}"),
        }
    }

    /// Record the document each bill's tracker page links. Needs no LLM.
    async fn run_bill_documents(&self, pipeline: &IngestPipeline<PostgresStore>) {
        match pipeline.ingest_bill_documents(self.concurrency).await {
            Ok(checked) => log::info!("bill documents: {checked} bill(s) checked"),
            Err(error) => log::error!("bill documents failed: {error}"),
        }
    }

    /// Read every outlet's news feeds and store the stories not held yet.
    /// Needs no LLM. Returns false when no feed could be read, or an outlet's
    /// stories could not be stored.
    async fn collect_news_feeds(&self, store: &PostgresStore, metrics: &dyn MetricsSink) -> bool {
        use msingi_ingest::news::{self, OUTLETS};
        use std::time::Duration;

        let client = news_client();
        let lookback = chrono::Utc::now() - chrono::Duration::hours(news::FEED_LOOKBACK_HOURS);
        let (mut read, mut failed, mut collected, mut new) = (0u32, 0u32, 0usize, 0u64);
        let mut store_failed = 0u32;

        for outlet in OUTLETS {
            let mut feeds: Vec<String> = Vec::new();
            match fetch_text(&client, outlet.homepage).await {
                Ok(html) => feeds = news::discover_feeds(&html, outlet.homepage),
                // Outlets that refuse the homepage still have their listed feeds.
                Err(error) if !outlet.feeds.is_empty() => {
                    log::info!("news-feeds: {} homepage: {error}", outlet.name)
                }
                Err(error) => log::warn!("news-feeds: {} homepage: {error}", outlet.name),
            }
            for feed in outlet.feeds {
                if !feeds.iter().any(|f| f == feed) {
                    feeds.push((*feed).to_owned());
                }
            }

            let mut articles = Vec::new();
            for feed in &feeds {
                let mut page = 1;
                loop {
                    let url = if page == 1 {
                        feed.clone()
                    } else {
                        news::feed_page_url(feed, page)
                    };
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    let parsed = match fetch_text(&client, &url).await {
                        Ok(xml) => news::parse_feed(&xml, outlet.name)
                            .map_err(|e| format!("unreadable feed: {e}")),
                        Err(error) => Err(error),
                    };
                    let parsed = match parsed {
                        Ok(parsed) => parsed,
                        Err(error) => {
                            if page == 1 {
                                failed += 1;
                                metrics.counter("news_failures", 1, &[("stage", "feed")]);
                                log::warn!("news-feeds: {} {url}: {error}", outlet.name);
                            }
                            break;
                        }
                    };
                    if page == 1 {
                        read += 1;
                    }
                    // Read older pages (WordPress `?paged=N`) until we pass the
                    // lookback. A feed that ignores the parameter repeats page
                    // one, which brings nothing new and ends the walk.
                    let fresh: Vec<_> = parsed
                        .items
                        .into_iter()
                        .filter(|a| !articles.iter().any(|b: &news::NewsArticle| b.url == a.url))
                        .collect();
                    let reached_lookback = fresh
                        .iter()
                        .filter_map(|a| a.published_at)
                        .min()
                        .is_none_or(|oldest| oldest < lookback);
                    let more =
                        !fresh.is_empty() && !reached_lookback && page < news::MAX_FEED_PAGES;
                    articles.extend(fresh);
                    if !more {
                        break;
                    }
                    page += 1;
                }
            }

            collected += articles.len();
            if self.dry_run {
                log::info!(
                    "news-feeds: {}: {} stories read",
                    outlet.name,
                    articles.len()
                );
                continue;
            }
            match store.store_news_articles(&articles).await {
                Ok(inserted) => {
                    new += inserted;
                    log::info!(
                        "news-feeds: {}: {} stories read, {inserted} new",
                        outlet.name,
                        articles.len()
                    );
                }
                Err(error) => {
                    store_failed += 1;
                    log::error!("news-feeds: {}: {error}", outlet.name);
                }
            }
        }

        metrics.counter("news_articles_collected", new, &[]);
        metrics.flush().await;
        log::info!(
            "news-feeds complete: {read} feed(s) read, {failed} failed, {collected} stories, {new} new, {store_failed} outlet(s) not stored{}",
            if self.dry_run {
                " (dry run, nothing written)"
            } else {
                ""
            }
        );
        read > 0 && store_failed == 0
    }

    /// Collect the latest stories, then match bills and topics against
    /// everything collected and keep the stories the model judges to be
    /// about each one.
    async fn run_news(
        &self,
        store: &PostgresStore,
        summarizer: &dyn Summarizer,
        metrics: &dyn MetricsSink,
    ) {
        use msingi_ingest::news;

        if !self.collect_news_feeds(store, metrics).await {
            log::error!("news: collection had failures; matching what is already collected");
        }

        let checked_at = chrono::Utc::now();
        let Some(mut subjects) = self
            .fetch_pending("news", || store.pending_bill_news(self.news_limit))
            .await
        else {
            return;
        };
        let room = self.news_limit.saturating_sub(subjects.len() as u32);
        if room > 0 {
            let Some(topics) = self
                .fetch_pending("news", || store.pending_topic_news(room))
                .await
            else {
                return;
            };
            subjects.extend(topics);
        }
        log::info!("news: {} bill(s) and topic(s) to check", subjects.len());

        let (mut judged, mut linked, mut failed) = (0u64, 0u64, 0u64);
        for subject in &subjects {
            let kind = subject.kind.as_str();
            let candidates = match news::match_terms(subject) {
                // Nothing to match on: record the match with no coverage.
                None => Vec::new(),
                Some(terms) => match store
                    .news_candidates(subject, &terms, news::MAX_CANDIDATES as u32)
                    .await
                {
                    Ok(candidates) => candidates,
                    Err(error) => {
                        failed += 1;
                        log::error!("news: {kind} {}: {error}", subject.name);
                        continue;
                    }
                },
            };

            let kept: Vec<String> = if candidates.is_empty() {
                Vec::new()
            } else {
                judged += 1;
                let prompt = news::relevance_prompt(subject, &candidates);
                let reply = match summarizer.summarize(&prompt).await {
                    Ok(reply) => reply,
                    Err(error) => {
                        failed += 1;
                        metrics.counter("news_failures", 1, &[("stage", "relevance")]);
                        log::warn!("news: {kind} {}: {error}", subject.name);
                        continue;
                    }
                };
                let Some(indexes) = news::parse_relevance(&reply, candidates.len()) else {
                    failed += 1;
                    metrics.counter("news_failures", 1, &[("stage", "relevance")]);
                    log::warn!(
                        "news: {kind} {}: no article list in the reply",
                        subject.name
                    );
                    continue;
                };
                log::info!(
                    "news: {kind} {}: kept {} of {} candidate(s)",
                    subject.name,
                    indexes.len(),
                    candidates.len()
                );
                for &i in &indexes {
                    log::info!("news:   {} ({})", candidates[i].title, candidates[i].outlet);
                }
                indexes
                    .into_iter()
                    .map(|i| candidates[i].url.clone())
                    .collect()
            };

            if self.dry_run {
                continue;
            }
            match store
                .store_news_links(subject, &kept, &self.model, checked_at)
                .await
            {
                Ok(()) => {
                    linked += kept.len() as u64;
                    metrics.counter("news_articles_linked", kept.len() as u64, &[("kind", kind)]);
                }
                Err(error) => {
                    failed += 1;
                    log::error!("news: {kind} {}: {error}", subject.name);
                }
            }
        }
        metrics.flush().await;
        log::info!(
            "news complete: {} checked, {judged} judged by the model, {linked} article(s) linked, {failed} failed{}",
            subjects.len(),
            if self.dry_run {
                " (dry run, nothing written)"
            } else {
                ""
            }
        );
    }

    /// Give bills the names they actually have and fold the duplicates those
    /// wrong names created. Needs no LLM.
    async fn run_bill_names(&self, pipeline: &IngestPipeline<PostgresStore>) {
        match pipeline.ingest_bill_names(self.concurrency).await {
            Ok(bills) => log::info!("bill names: {bills} bill(s) on record"),
            Err(error) => log::error!("bill names failed: {error}"),
        }
    }
}

#[derive(ValueEnum, Clone)]
enum EnrichTarget {
    BillMentions,
    BillJourneys,
    BillSpeakers,
    Topics,
    TopicSpeakers,
    Sittings,
    Youtube,
    Standings,
    BillStages,
    BillDocuments,
    BillNames,
    NewsFeeds,
    News,
}

impl Display for EnrichTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BillMentions => write!(f, "bill-mentions"),
            Self::BillJourneys => write!(f, "bill-journeys"),
            Self::BillSpeakers => write!(f, "bill-speakers"),
            Self::Topics => write!(f, "topics"),
            Self::TopicSpeakers => write!(f, "topic-speakers"),
            Self::Sittings => write!(f, "sittings"),
            Self::Youtube => write!(f, "youtube"),
            Self::Standings => write!(f, "standings"),
            Self::BillStages => write!(f, "bill-stages"),
            Self::BillDocuments => write!(f, "bill-documents"),
            Self::BillNames => write!(f, "bill-names"),
            Self::NewsFeeds => write!(f, "news-feeds"),
            Self::News => write!(f, "news"),
        }
    }
}

/// HTTP client for news feeds and outlet homepages.
fn news_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent("Mozilla/5.0 (compatible; msingi-pipeline)")
        .build()
        .unwrap_or_else(|e| {
            log::error!("news: failed to build HTTP client: {e}");
            process::exit(1);
        })
}

/// GET a page as text, treating any non-success status as an error.
async fn fetch_text(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let response = client.get(url).send().await.map_err(|e| e.to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    response.text().await.map_err(|e| e.to_string())
}

fn parse_date(s: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| format!("expected YYYY-MM-DD, got '{s}'"))
}

#[tokio::main]
async fn main() {
    env_logger::Builder::new()
        .filter_level(log::LevelFilter::Info)
        .init();

    let cli = Cli::parse();

    let store = PostgresStore::connect(&cli.database_url)
        .await
        .unwrap_or_else(|e| {
            log::error!("DB connect failed: {e}");
            process::exit(1);
        });

    store.migrate().await.unwrap_or_else(|e| {
        log::error!("Migration failed: {e}");
        process::exit(1);
    });

    let scraper = HansardScraper::new().unwrap_or_else(|e| {
        log::error!("Failed to create scraper: {e}");
        process::exit(1);
    });

    match cli.command {
        Command::Ingest(cmd) => {
            let pipeline = match &cli.metrics_url {
                Some(url) => {
                    log::info!("Metrics: pushing to {url}");
                    IngestPipeline::new(scraper, store)
                        .with_dry_run(cmd.dry_run)
                        .with_refresh_existing(cmd.refresh_existing)
                        .with_metrics(PrometheusPushSink::new(url, "msingi-pipeline"))
                }
                None => IngestPipeline::new(scraper, store)
                    .with_dry_run(cmd.dry_run)
                    .with_refresh_existing(cmd.refresh_existing)
                    .with_metrics(NoopSink),
            };
            cmd.run(&pipeline).await;
        }
        Command::Enrich(cmd) => {
            let pipeline = match &cli.metrics_url {
                Some(url) => {
                    log::info!("Metrics: pushing to {url}");
                    let llm = cmd
                        .summarizer()
                        .with_metrics(Arc::new(PrometheusPushSink::new(url, "msingi-pipeline")));
                    IngestPipeline::new(scraper, store)
                        .with_summarizer(llm)
                        .with_dry_run(cmd.dry_run)
                        .with_metrics(PrometheusPushSink::new(url, "msingi-pipeline"))
                }
                None => {
                    let llm = cmd.summarizer();
                    IngestPipeline::new(scraper, store)
                        .with_summarizer(llm)
                        .with_dry_run(cmd.dry_run)
                        .with_metrics(NoopSink)
                }
            };
            cmd.run(&pipeline).await;
        }
    }
}
