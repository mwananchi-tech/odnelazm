# Enrichment

How `odnelazm-pipeline enrich <target>` generates AI summaries for bills, topics, and sittings with a locally running LM Studio model. For command-line flags see the [ingest README](../crates/odnelazm-ingest/README.md#enrich); this document explains what the code actually does.

Entry points:

- `crates/odnelazm-ingest/src/bin/pipeline.rs` — CLI and the per-target batch loops (`run_bill_mentions`, `run_sittings`, …)
- `crates/odnelazm-ingest/src/enricher/lm_studio.rs` — `LmStudioSummarizer`, the LM Studio client
- `crates/odnelazm-ingest/src/enricher/prompts.rs` — prompt builders and transcript rendering
- `crates/odnelazm-ingest/src/postgres.rs` — `pending_*` queries and `store_*_summary` writes

## The summarizer

`Summarizer` (`summarize.rs`) is a one-method async trait — the pipeline is provider-agnostic. The shipped implementation, `LmStudioSummarizer`, talks to LM Studio's native chat endpoint (`POST {llm-url}/api/v1/chat`) with a 600-second timeout and the configured temperature. It handles reasoning models (Qwen3-style) by taking the **last** output item of type `message`, skipping reasoning blocks entirely.

If LM Studio is not running or no model is loaded, calls fail per-item; the loop logs and continues (see error handling below), so start LM Studio and load the model first:

```bash
# LM Studio: load a model and start the server, then verify:
curl -s http://127.0.0.1:1234/api/v0/models
```

## The batch loop

Every target follows the same shape:

1. **Fetch a batch.** `store.pending_*_summaries(batch)` returns rows needing work.
2. **Stop when empty.** An empty batch ends the target.
3. **Summarise concurrently.** The batch is chunked into groups of `--concurrency`; `futures::future::join_all` runs each prompt concurrently.
4. **Persist per result.** Successes write the summary with the model identifier used; the pending query then stops returning that row.
5. **Failures are non-fatal.** A failed call increments the `summary_failures` counter and logs a warning; the row simply stays pending and is retried on the next run. Store errors are likewise logged and skipped (`.ok()`).
6. **Flush metrics** after each chunk, log running totals, repeat.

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

The sitting summary prompt asks for fixed markdown sections (Bills and Legislation, Questions and Statements, Motions and Notices, Key Debates and Controversies, Overall Tone) under 500 words; the member-contribution prompts ask for 2–3 factual sentences. All prompts instruct the model not to invent details.

`transcript_to_text` renders a sitting's stored `raw_json` (camelCase keys) into `[Speaker]: content` lines under `##` section / `###` subsection headings; appearance-level prompts ship the whole transcript and tell the model to focus on one section.

## Metrics

When `--metrics-url` points at a Prometheus pushgateway, the pipeline pushes after each batch:

| Metric | Type | Description |
|---|---|---|
| `summaries_written` | counter | Summaries persisted, labelled by `target` and `model` |
| `summary_failures` | counter | LLM call failures, labelled by `target` |
| `llm_input_tokens` | counter | Input tokens fed to the model (from LM Studio stats) |
| `llm_output_tokens` | counter | Output tokens generated |
| `llm_reasoning_tokens` | counter | Reasoning/chain-of-thought tokens |
| `llm_tokens_per_second` | gauge | Throughput of the most recent call |
| `llm_time_to_first_token_seconds` | gauge | Latency to first token |

Omitting `--metrics-url` disables pushing entirely (a no-op sink is wired in) with no effect on summaries.

## Running

```bash
make enrich-bill-mentions MODEL=qwen/qwen3.5-9b METRICS_URL=http://localhost:9091
make enrich-all MODEL=google/gemma-4-e4b
```

`make enrich-*` targets build the release binary first; see the Makefile for the full list. For long-running enrichment keep the monitoring stack up (`make metrics-up`) and watch Grafana at `http://localhost:3001`.
