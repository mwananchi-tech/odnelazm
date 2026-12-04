# Enrichment

How `msingi-pipeline enrich <target>` generates AI summaries for bills, topics, and sittings with an OpenAI-compatible LLM provider. For command-line flags see the [ingest README](../crates/msingi-ingest/README.md#enrich); this document explains what the code actually does.

Entry points:

- `crates/msingi-ingest/src/bin/pipeline.rs` — CLI and the per-target batch loops (`run_bill_mentions`, `run_sittings`, …)
- `crates/msingi-ingest/src/enricher/chat_completions.rs` — `ChatCompletionsSummarizer`, the provider-agnostic LLM client
- `crates/msingi-ingest/src/enricher/prompts.rs` — prompt builders and transcript rendering
- `crates/msingi-ingest/src/postgres.rs` — `pending_*` queries and `store_*_summary` writes

## The summarizer

`Summarizer` (`summarize.rs`) is a one-method async trait — the pipeline is provider-agnostic. The shipped implementation, `ChatCompletionsSummarizer`, speaks the **OpenAI-compatible chat-completions API**, which virtually every provider serves — including local ones:

| Provider | `--llm-url` | `--api-key` |
|---|---|---|
| LM Studio (local) | `http://127.0.0.1:1234` | not needed |
| OpenRouter | `https://openrouter.ai/api/v1` | OpenRouter key |
| OpenAI | `https://api.openai.com/v1` | OpenAI key |
| Groq | `https://api.groq.com/openai/v1` | Groq key |
| OpenCode Go | `https://opencode.ai/inference/go/openai/v1` | OpenCode key |

The base URL is normalised automatically: a URL ending in `/v1` gets `/chat/completions` appended, anything else gets `/v1/chat/completions`, and a complete endpoint is used as-is. Pass the full `/v1` base for gateways with nonstandard prefixes (like OpenCode Go above).

Details worth knowing:

- A 600-second total timeout covers long transcripts on slower providers, and a 300-second read timeout means a stalled generation (e.g. a demand-queued free-tier pool) fails fast into the next model instead of hanging.
- The model spec accepts a **comma-separated fallback chain**: `gemini-3.8-flash,gemini-3-flash-preview` tries the first model, falls through on error or stall, and deprioritises a failing model for ten minutes so repeated calls skip it. The chain self-heals in both directions — a spiking model is skipped automatically, and a recovered one is preferred again once its cooldown passes. No manual flipping needed.
- A **last-resort provider** (`--fallback-llm-url` / `--fallback-model` / `--fallback-api-key`, or `LLM_FALLBACK_*`) is tried only after the primary provider's whole chain fails — the slot for a metered key (e.g. an OpenCode Go subscription) that should stay untouched while the free providers answer. A partial fallback configuration is warned about and ignored.
- The API key is optional (`--api-key` or `LLM_API_KEY`) — local servers need none.
- If `LLM_SESSION_ID` is set, it is sent as `x-opencode-session`; the OpenCode Go gateway requires a stable session id, other providers ignore the header.
- Empty or missing assistant content is an error — reasoning models that answer in a separate reasoning field are rejected rather than summarised from their chain of thought.
- When the provider reports token usage, it is emitted as `llm_input_tokens` / `llm_output_tokens` / `llm_reasoning_tokens` counters and a `llm_tokens_per_second` gauge, labelled by the model that actually handled the call; `llm_model_fallbacks` counts each failure that fell through to the next model.

## Scheduled runs (CI)

`.github/workflows/enrich.yml` runs enrichment on a daily cron (03:00 UTC) plus manual `workflow_dispatch`. The no-LLM targets that re-read mzalendo (`bill-stages`, `bill-documents`, `bill-names`, `standings`) run separately in `.github/workflows/mzalendo-refresh.yml`, on Mondays and Thursdays at 02:00 UTC: those facts change slowly, and twice a week keeps load on a third-party site low. Nothing is hardcoded: the database and provider come from repository configuration. There are two provider slots:

- **Primary** — secrets `ENRICH_DATABASE_URL` and `ENRICH_LLM_API_KEY`, variables `ENRICH_LLM_BASE_URL` and `ENRICH_LLM_MODEL`. Every target uses it by default.
- **Secondary (optional)** — secret `ENRICH_SECONDARY_LLM_API_KEY`, variables `ENRICH_SECONDARY_LLM_BASE_URL`, `ENRICH_SECONDARY_LLM_MODEL`, and `ENRICH_SECONDARY_TARGETS` (a space-separated list of targets routed to it). Listed targets fall back to the primary when the secondary is unconfigured.
- **Last resort (optional)** — secret `ENRICH_FALLBACK_LLM_API_KEY`, variables `ENRICH_FALLBACK_LLM_BASE_URL` and `ENRICH_FALLBACK_LLM_MODEL`. Every target falls through to this provider only after its own chain fails entirely — the right home for a metered OpenCode Go key that should stay untouched while free providers answer.

The two slots enable a **hybrid split entirely through settings** — for example a large-context free primary (Gemini Flash) handling the full-transcript targets while a free OpenRouter model handles the short-prompt ones:

| Setting | Value |
|---|---|
| `ENRICH_LLM_BASE_URL` / `ENRICH_LLM_MODEL` | Gemini endpoint / `gemini-3.8-flash,gemini-3-flash-preview` → **bill-mentions, sittings** (full transcripts, 1M context; the chain auto-falls-back when a pool is demand-queued) |
| `ENRICH_SECONDARY_LLM_BASE_URL` / `ENRICH_SECONDARY_LLM_MODEL` | `https://openrouter.ai/api/v1` / `particle-ai/particle-1:free,baidu/ernie-5.5-flash-preview:free,google/gemma-4-31b-it:free` |
| `ENRICH_SECONDARY_TARGETS` | `topics topic-speakers bill-speakers bill-journeys` |

`topics` also embeds full transcripts (~30–75K tokens at worst), so every secondary pick must carry a comfortably larger context — 1M for the particle and ernie models, 262K for gemma-4-31b. All three were quality-checked against a real pipeline-shaped prompt. OpenRouter's free-model slugs and their upstream capacity rotate over time — when a pick stops resolving or stays rate-limited, choose another from https://openrouter.ai/models and update the variable. Until the primary is configured, the run exits with a notice instead of failing. Targets run sequentially and idempotently, so a partial failure is retried by the next scheduled run. Each summary target gets 40 minutes by default (repository variable `ENRICH_TIME_BUDGET_MINS` overrides it), so one large backlog, such as the topics backfill, cannot use the whole 300 minute job and starve the targets after it.

## The batch loop

Every target follows the same shape:

1. **Fetch a batch.** `store.pending_*_summaries(batch)` returns rows needing work.
2. **Stop when empty.** An empty batch ends the target.
3. **Summarise concurrently.** The batch is chunked into groups of `--concurrency`; `futures::future::join_all` runs each prompt concurrently.
4. **Persist per result.** Successes write the summary with the model identifier used; the pending query then stops returning that row.
5. **Failures are non-fatal.** A failed call increments the `summary_failures` counter and logs a warning; the row simply stays pending and is retried on the next run. Store errors are likewise logged and skipped (`.ok()`).
6. **Flush metrics** after each chunk, log running totals, repeat.
7. **Stop early when stuck or out of time** (`enricher/guard.rs`). A failed row stays pending, so when the provider keeps failing the next batch is the same rows and the loop would never end; it would hammer the provider and burn the fallback provider's quota until the job timed out. The loop stops after three batches in a row that wrote nothing, and the run then exits non-zero. `--time-budget-mins` (env `ENRICH_TIME_BUDGET_MINS`) also stops a target once it has used that many minutes, leaving the rest pending for the next run.

The `sittings` target internally caps concurrency at 2 (`self.concurrency.min(2)`) because full transcripts are large; everything else honours the flag.

## What counts as pending

Every pending query selects rows that are `active` and either have no summary yet or have a **stale** one:

```sql
WHERE bm.active AND bm.speech_count > 0
  AND (bm.summary IS NULL OR bm.summary_stale_at IS NOT NULL)
```

Staleness is the bridge from ingestion: reconciliation never clears summary text, but when the summary-relevant input changes it sets `*_stale_at` (input hashes tracked by migration 0016). Enrichment replaces the text, records the current input hash and `summary_model`, and clears `*_stale_at`. Inactive rows keep their summaries for audit and recovery but are never re-summarised.

This makes every target **idempotent**: re-running skips fresh summaries and regenerates only missing or stale ones.

## Targets

| Target | Summarises | Context fed to the prompt | Summary lands in |
|---|---|---|---|
| `bill-mentions` | One bill's appearance in a sitting: the debate, arguments, outcome | Full sitting transcript + the bill's section | `bill_mentions.summary` |
| `bill-journeys` | A bill's full legislative journey across all sittings | Each mention's date/house/stage plus its existing summary (or speakers' text) | `bills.summary` |
| `bill-speakers` | One speaker's contributions to a bill debate | `SummaryContext` + that speaker's concatenated contributions | `bill_mention_speakers.summary` |
| `topics` | One topic's appearance: all contributions across speakers | Full sitting transcript + the topic's section | `topics.summary` |
| `topic-speakers` | One speaker's contributions to a topic | `SummaryContext` + that speaker's concatenated contributions | `topic_speakers.summary` |
| `sittings` | Full structured summary of a sitting | Full transcript + existing non-AI summary for reference | `sittings.generated_summary` |
| `youtube` | **No LLM.** Links each sitting to its archived Parliament live stream and stores the stream's auto-generated transcript | — | `sittings.youtube_url`, `sittings.youtube_transcript` |
| `standings` | **No LLM.** Re-reads every member profile for the "Not currently serving" banner and records why service ended (deceased, resigned, recalled, term ended) with the date and citation | — | `members.standing_end`, `members.standing_ended_on`, `members.standing_note`, `members.standing_source_url` |
| `bill-stages` | **No LLM.** Reads mzalendo's bill tracker and records where each bill stands (signed into law, passed, withdrawn or lapsed, still in the House) with the stage date and journey | — | `bills.tracker_url`, `bills.stage`, `bills.stage_kind`, `bills.stage_date`, `bills.stage_history` |
| `bill-documents` | **No LLM.** Reads the parliament.go.ke file each bill's tracker page links, and whether it is the bill's own text or the Bills Tracker PDF | — | `bills.document_url`, `bills.document_kind`, `bills.document_checked_at` |
| `bill-names` | **No LLM.** Corrects bill names that Hansard derived from section headings ("Message Passage Of The Finance Bill"), taking the tracker's official title where it agrees, and folds the duplicate bills those wrong names created into one row | — | `bills.name`, `bills.name_source`, `bills.name_checked_at`; merged bills' debates move to the survivor |
| `news-feeds` | **No LLM.** Reads Kenyan outlets' RSS feeds and stores each new story's headline, link, outlet, date, image and a short snippet | — | `news_articles` |
| `news` | Which collected stories are about each recently debated bill and each recent statement or question | Matching stories (headline, outlet, date, snippet) plus the bill's or topic's summary | `bill_news`, `topic_news` |

The sitting summary prompt asks for fixed markdown sections (Bills and Legislation, Questions and Statements, Motions and Notices, Key Debates and Controversies, Overall Tone) under 500 words; the member-contribution prompts ask for 2–3 factual sentences. All prompts instruct the model not to invent details.

`transcript_to_text` renders a sitting's stored `raw_json` (camelCase keys) into `[Speaker]: content` lines under `##` section / `###` subsection headings; appearance-level prompts ship the whole transcript and tell the model to focus on one section.

## The youtube target (no LLM)

`youtube` is enrichment without a model. It runs three stages per pending sitting, reusing whatever already landed:

1. **Stream link.** The channel's archived streams are listed via `yt-dlp --flat-playlist` (the full catalog, thousands of streams back years; the recent-window HTML scrape is the fallback when yt-dlp is unavailable). Stream titles are matched to sittings by house, date, and morning/afternoon marker, and every stored link is gated on the stream's exact live-start timestamp agreeing with the sitting's date and session, so a drifted title can miss a candidate but never produce a wrong link.
2. **Transcript.** The auto-generated captions, fetched through yt-dlp as `json3` (YouTube's `timedtext` endpoint is pot-gated against scraping contexts). Stored as timestamped `sitting_transcript_segments` rows, the canonical form, with the flattened reading text derived into `sittings.youtube_transcript`.
3. **Section alignment.** The official transcript's section boundaries are aligned against the caption timeline: each boundary is probed with its opening 12 words and its title, and a probe matches only after the previous boundary's timestamp, walking past occurrences in the sitting summary that enumerates the day's orders. Results land in `sitting_section_timestamps`, which Bunge Hub renders as tap-to-seek chips on section headers. Unmatched boundaries get no chip, never a wrong jump.

Its pending semantics differ from the LLM targets: a sitting stays pending while it lacks a link, a transcript, or alignment, and each pass is a **single scan of the most recent 500 pending sittings** — the loop-until-empty batch shape would never terminate, since the channel covers sittings the database may not have and vice versa. yt-dlp must be on `PATH` (CI installs it per run; locally `brew install yt-dlp`); without it the target degrades to the recent-window HTML listing and link-only enrichment, retried next run.

## The standings target (no LLM)

The member roster only shows who is currently listed, so it cannot explain a
departure. That fact lives on the profile page: a `p.profile-note` banner with
a "Not currently serving" badge, a reason sentence, a date, and usually an
official notice link. `standings` walks **every** stored member profile,
including those the roster no longer lists, and refreshes those columns.

The `Status` fact is the entry route (Elected or Nominated) and does not change
when a member leaves; `standing_end` is the exit. Stores are COALESCEd, so a
member recorded as deceased, resigned, recalled, or term-ended stays that way
even if a later fetch cannot read the banner. `recalled` exists for Article 104
recalls; none has happened in the 13th Parliament.

## The bill-stages target (no LLM)

Bills reach us through Hansard, which only ever records debate stages. A bill
that passes, is withdrawn, or is signed into law simply stops appearing, and the
transcript cannot say which of those happened. mzalendo's bill tracker holds the
answer: one row per bill, with a stage badge, a date, and a stepper of the
stages it has been through.

`bill-stages` walks every page of the tracker listing, matches each row to a
stored bill, then fetches the row's detail page for the date and the journey.
Matching prefers the printed bill number, since it is stated identically on both
sides once punctuation and spacing are ignored; the fallback is the normalized
name plus year, which strips a leading "The" and a trailing year ("The Kenya
Revenue Authority Bill, 2026" matches "Kenya Revenue Authority Bill").

Stages are bucketed into `stage_kind` so the site can filter: `law` (signed into
law), `passed` (through both Houses, awaiting assent), `stopped` (withdrawn,
lapsed, or rejected), `in_progress` (anywhere from First Reading to Presidential
Assent), and `unrecorded` (the tracker has no stage). `stage` keeps the tracker's
own label. `stage_history` keeps the stepper as JSON so a bill page can draw the
timeline.

A tracker bill we never debated cannot be matched, which is expected and
recorded as skipped, not failed. Failed fetches do fail the run.

## The bill-documents target (no LLM)

A bill's tracker page names the parliament.go.ke file mzalendo read the record
from, and that file is the bill's own text for most bills. `bill-documents`
fetches that page again and stores the link with its kind: `bill` for the
bill's text, `tracker` for the Bills Tracker PDF that mzalendo falls back to
when it has no checked copy. The kind is kept so the site never labels a
tracker PDF as the bill.

Only bills with no link yet, or one checked more than 30 days ago, are fetched,
which keeps a nightly run to a handful of pages after the first complete walk.
A page with no link still records the check, so it is not refetched every run.

## The bill-names target (no LLM)

Hansard names a bill by the day's agenda item, not by the bill. "Message Passage
Of The County Governments Additional Allocations Bill" and "Committee Of The
Whole House The County Governments Additional Allocations Bill" are one bill, and
they arrive as two rows. Some headings carry no name at all: "Reduction Of The
Publication Period Of A Specified Bill" only makes sense with the tracker page
that gives its title.

`bill-names` reads every stored bill (tracker pages whose title is more than 30
days old are refetched) and decides, deterministically, what each is called:

1. **Clean the transcript name.** Procedural prefixes are stripped until the
   name is the bill's own. A name is only rewritten when a prefix was actually
   removed, so an already-clean name never changes.
2. **Take the tracker title when it is safe.** The official title replaces the
   name only when the stored and official printed numbers agree and the two
   names describe the same bill (`similar_bill_names`). A tracker page that
   names a different bill is ignored, and a title that only reworded ours
   ("Appropriations" for "Appropriation") does not overwrite it. A name that
   already is the tracker title outranks any spelling cleaned from a heading.
3. **Merge duplicates.** Rows whose cleaned names match after punctuation and
   casing (`alnum_key`) are the same bill unless their printed numbers
   contradict it. The year a bill was debated is not evidence: one bill is
   often debated across two years. A row with no number joins the bill of the
   year it was debated, or the most complete one. Rows with the identical
   printed number also merge when their names describe the same bill
   ("Allocation" and "Allocations", "Co-ordination" and "Coordination");
   unrelated bills do share printed numbers in Hansard, but never similar
   names. The survivor is the most complete row: numbered, tracker linked,
   already correctly named, most debated. Its debates, speakers and counts
   move across; colliding mentions and speaker rows are combined rather than
   dropped, and any summary whose input changed is marked stale, never
   cleared.
4. **Tell recurring bills apart.** Appropriation, Finance, Division of Revenue
   and their like come back every year under the same name. The most debated
   bill keeps the plain name; the rest become "Name, 2025", then "Name, 2025
   (Senate Bill No. 8 of 2026)" if that is taken too. Grouping ignores these
   suffixes, so a later run keeps each bill on the name it was given. A name
   that could not be placed is logged and left alone.

Renames run inside one transaction behind unique temporary names, so a swap
cannot trip the unique constraint. Merges delete the duplicate row only after
every debate and speaker has been repointed, and the whole plan is applied
atomically: a failure leaves every name as it was.

The extractor is deliberately left alone. It has no way to know that today's
"Finance Bill" is a different bill from last year's, so fixing names belongs in a
target that can see every bill at once, and this target also absorbs the
procedural names future ingests add.

## The news-feeds and news targets

Together these find press coverage for bills and for statements and questions
raised in the House, so Bunge Hub can show what was reported alongside what
was said.

### news-feeds (no LLM)

Kenyan outlets publish RSS feeds of their latest stories. The outlets are
listed in `news::OUTLETS` (`crates/msingi-ingest/src/news.rs`): Nation, The
Standard, Citizen Digital, Capital FM, KBC, People Daily, Kenyans.co.ke and
Tuko. For each one the target reads the homepage and takes the feeds it
advertises (`<link rel="alternate" type="application/rss+xml">`), plus any
feeds listed for outlets whose homepage does not advertise them or refuses us.
Comment feeds are skipped.

Feeds only hold the last day or so. Paged feeds (WordPress, `?paged=N`) are
read back until 36 hours ago or ten pages; a feed that ignores the parameter
returns page one again, which adds nothing new and ends the walk. Each story
is stored once by URL in `news_articles`: headline, outlet, publication date,
image, and the first 400 characters of the feed's description as plain text.
The snippet is used only for matching and is never shown. Article text is
never fetched.

Because feeds roll over quickly, `news-feeds.yml` runs this every three hours.
It needs only the database secret. A run where no feed can be read exits
non-zero.

### news

`news` collects the latest stories first, then:

1. **Picks subjects.** Bills debated in the last 90 days, then statements and
   questions (`section_type` containing "statement") from the last 30 days
   that have a summary. Either kind is due only when stories have arrived
   since its last match (`news_checked_at`). A run checks at most
   `--news-limit` subjects (default 300).
2. **Finds candidates** in Postgres full-text search over each story's
   headline and snippet (`news_articles.search`, English stemming). A bill
   matches as an exact phrase with the year and number dropped ("The Finance
   Bill, 2025" becomes "Finance Bill"), published between 30 days before its
   first debate and 60 days after its last. A topic matches when a story
   contains at least two of up to six content words from its title, published
   between 3 days before its sitting and 21 days after. Only stories collected
   since the subject's last match and not yet linked to it are candidates, so
   nothing is judged twice. At most 20, newest first.
3. **Judges.** Subjects with candidates go to the model with the bill's or
   topic's summary and each candidate's headline, outlet, date and snippet. It
   replies with the numbers of the stories about that bill or matter. Words
   alone pull in other bills with similar names and stories that only share
   terms; the prompt tells the model to drop those and anything it is unsure
   of. At most 8 links per subject per run.
4. **Stores** the kept links in `bill_news` or `topic_news` with the model
   that judged them, and sets `news_checked_at` to the time the run started.
   A subject with no candidates costs no model call and is simply marked.

A model failure, or a reply with no number list, leaves the subject pending
for the next run. `--dry-run` reads feeds and judges candidates but writes
nothing, logging each kept headline.

When `bill-names` renames a bill or merges duplicates, the bill's
`news_checked_at` is cleared so it is matched again under the corrected name,
and the duplicates' links move to the surviving bill.

The prompts are short, so `news` suits the secondary provider
(`ENRICH_SECONDARY_TARGETS`). The nightly cron runs it right after
`youtube`, ahead of the long summary targets, so a run that hits the job
timeout still links coverage. Coverage starts from when collection began;
there is no backfill of older stories.

## Metrics

When `--metrics-url` points at a Prometheus pushgateway, the pipeline pushes after each batch:

| Metric | Type | Description |
|---|---|---|
| `summaries_written` | counter | Summaries persisted, labelled by `target` and `model` |
| `summary_failures` | counter | LLM call failures, labelled by `target` |
| `news_articles_collected` | counter | New stories stored from news feeds |
| `news_articles_linked` | counter | Stories the `news` target linked, labelled by `kind` (`bill` or `topic`) |
| `news_failures` | counter | Feeds that could not be read or model calls that failed, labelled by `stage` (`feed` or `relevance`) |
| `llm_input_tokens` | counter | Input tokens fed to the model (from provider usage stats) |
| `llm_output_tokens` | counter | Output tokens generated |
| `llm_reasoning_tokens` | counter | Reasoning/chain-of-thought tokens |
| `llm_model_fallbacks` | counter | Failures that fell through to the next model in the chain, labelled by the failed model |
| `llm_tokens_per_second` | gauge | Throughput of the most recent call |

Omitting `--metrics-url` disables pushing entirely (a no-op sink is wired in) with no effect on summaries.

## Running

```bash
# Local LM Studio (default provider)
make enrich-all MODEL=google/gemma-4-e4b

# Any OpenAI-compatible provider, via the Makefile passthrough
make enrich-all LLM_URL=https://openrouter.ai/api/v1 \
     LLM_API_KEY=sk-or-... MODEL=qwen/qwen3.5-9b METRICS_URL=http://localhost:9091
```

`make enrich-*` targets build the release binary first; `LLM_URL` and `LLM_API_KEY` route them to any provider (see the table above). For long-running enrichment keep the monitoring stack up (`make metrics-up`) and watch Grafana at `http://localhost:3001`. Scheduled CI runs are described above under "Scheduled runs (CI)".
