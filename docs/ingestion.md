# Ingestion

How `odnelazm-pipeline ingest` scrapes parliamentary sittings and members from mzalendo.com and stores them in PostgreSQL. For command-line flags see the [ingest README](../crates/odnelazm-ingest/README.md); this document explains what the code actually does.

Entry points:

- `crates/odnelazm-ingest/src/bin/pipeline.rs` — CLI parsing, wiring, startup
- `crates/odnelazm-ingest/src/pipeline.rs` — `IngestPipeline` orchestration and run accounting
- `crates/odnelazm-ingest/src/postgres.rs` — `PostgresStore` implementation of `DataStore`
- `crates/odnelazm-ingest/src/extract/` — deterministic extraction from a parsed sitting

## Startup

Every pipeline invocation, including `--dry-run`:

1. Connects to PostgreSQL (`--database-url` or `DATABASE_URL`).
2. Applies **all** migrations via `store.migrate()`. Migrations are a single concatenated script (`MIGRATIONS` in `postgres.rs`) executed with `sqlx::raw_sql` on every startup, so each file must be idempotent (`IF NOT EXISTS`, `ON CONFLICT`).
3. Builds a `HansardScraper` (one client for the archive site, one for the current site).

## Source routing and identity

Two sources with different site generations:

| Source key | Base URL | Used for |
|---|---|---|
| `mzalendo-archive` | `info.mzalendo.com` | Sittings before **2013-03-28** (HTML parsing) |
| `mzalendo-current` | `mzalendo.com` | Sittings on/after the cutoff (HTML listing + official PDF transcript) |

`sitting_source_keys()` in `pipeline.rs` decides which source keys a sitting ingest claims: archive only if the range ends before the cutoff, current only if it starts on/after the cutoff or no dates are given, both if the range spans it. The scraper itself (`unified/scraper.rs`) routes listings the same way and merges both sources in parallel for spanning ranges.

Identity is decoupled from URLs because the current site has been redesigned:

- Canonical rows live in `sittings` / `members`; source-specific identity lives in `sitting_sources` / `member_sources` (`data_sources` registry, migrations 0015+).
- An **external key** is preferred: the numeric document id for current sittings (`/democracy-tools/hansard/document/2438/` and the older `...-sitting-2438` slug form share the key `2438`), the person slug for members. Archive sitting URLs have no external key and match on normalized URL only.
- A listing counts as already ingested when its source key matches **and** (external keys match, or normalized URLs match). Namespaces are kept separate: an archive row never suppresses a current listing.
- URLs are normalized (host/scheme canonicalised, query and fragment stripped, trailing slash trimmed) in `store.rs`.

## Ingest flow (sittings)

All sitting ingestion funnels through `IngestPipeline::ingest_sittings`, whether it came from `ingest`, a date range, or `--refresh-existing`:

```
start_ingestion_run (per routed source)
        │
list_sittings ──► classify each listing:
        │            ├─ ExternalPdf ──────────► skipped + unsupported  (run goes partial)
        │            ├─ already ingested ─────► skipped                (unless --refresh-existing)
        │            └─ actionable ───────────┐
        │                                     ▼
        │                    batches of `concurrency`: get_sitting → extract → reconcile
        │
finish_ingestion_run (validated accounting, status succeeded|partial|failed)
```

1. **Audit rows first.** One `ingestion_runs` row per routed source key is created *before* any network call, so a crash always leaves a `running` row with no `finished_at` for an operator to investigate.
2. **Discovery.** `scraper.list_sittings(options)` returns listings tagged with `source` and `kind`. A discovery failure finishes every run as `failed` and exits 1.
3. **Classification.** Each listing becomes exactly one outcome:
   - `kind == ExternalPdf`: the pipeline has no parser that can prove an externally hosted PDF yields the same complete extraction as a transcript, so it **fails closed** — recorded as skipped with reason `unsupported_external_pdf`, forcing a `partial` run and a non-zero exit even if everything else succeeds.
   - Already ingested (matched via `list_ingested_sitting_sources`): skipped, counted in `error_metadata.already_ingested_count`. Suppressed by `--refresh-existing`.
   - Otherwise: actionable.
4. **Fetch + extract.** Actionable listings are processed in chunks of `--concurrency`. `get_sitting` detects the source from the URL and either parses the archive HTML or extracts the current PDF deterministically in-process (`current/pdf.rs`, pure-Rust `pdf-inspector`; OCR-requiring PDFs are rejected with an explicit error). Each parsed sitting then goes through deterministic extraction (below). A fetch or parse failure records stage `fetch_or_parse`; a store failure records stage `store`.
5. **Transactional reconciliation.** `store.reconcile_sitting` writes the whole sitting snapshot in one transaction (below).
6. **Completion.** Each run's counts are accumulated in a `RunAccumulator` and written once by `finish_ingestion_run`. If anything failed or was unsupported, the command returns `IngestError::Incomplete` and exits 1 — `succeeded` runs are the only ones with a zero exit.

### Deterministic extraction

Everything derivable without an LLM is extracted deterministically in `extract/` from the parsed `HansardSitting`:

- **Speakers** (`extract/speakers.rs`): tallies speech counts per unique `(name, url)` pair across all contributions. `is_noise_speaker` drops collective address terms ("Hon. Members"), role fragments ("Hon", "Sen"), presiding-role-plus-motion artifacts ("Hon. Speaker, I beg to move"), digits-first garbage, and implausibly long names.
- **Bills** (`extract/bills.rs`): finds debate segments whose subsection title (or flat section type, for archive-style sections) names a bill — must end in `BILL`/` ACT`, pass exclusion patterns (e.g. NG-CDF, constituency matters), and survive stage-prefix stripping (`CONSIDERATION OF THE REPORT ON THE …` → bill name). For each mention: legislative stage from the title or the "be read a … Time" phrasing, bill number and year from the `(National Assembly|Senate) Bill No. N of YYYY` regex, sponsor as the first speaker to say "I beg to move", and per-speaker concatenated contributions.
- **Topics** (`extract/topics.rs`): subsections under section types like `QUESTIONS AND STATEMENTS`, `STATEMENTS`, `NOTICES OF MOTION(S)`, `COMMUNICATION FROM THE CHAIR`, `ADJOURNMENT`. Skips bill/act titles and bill-citation announcements (the bill extractor owns those), and subsections with no non-noise contributions. Produces per-speaker concatenated contributions per topic.

### Reconciliation model

`reconcile_sitting` (`postgres.rs`) is one transaction:

1. **Upsert the canonical sitting.** Updates preserve derived data: AI summaries are never overwritten (COALESCE), but if the summary-relevant input changed, `*_stale_at` is set (input hashes are tracked by migration 0016) so enrichment regenerates them.
2. **Deactivate, then reactivate.** All sitting-scoped derived rows (`sitting_speakers`, `bill_mentions`, `bill_mention_speakers`, `topics`, `topic_speakers`) are flipped to `active = false` first, then the current extraction snapshot is upserted and marked active. Rows missing from the new snapshot stay inactive — **derived rows are never deleted**, and their summaries survive for audit and recovery. Application queries must filter on `active`.
3. **Link speakers** to canonical members (speech counts) and bill sponsors to members.

The result: a sitting's active projections always exactly match its latest successful extraction, and the transaction makes partial states invisible.

## Members

- `ingest_members(parliament)`: fetches all members of both houses for a parliament from the **current** source only, upserts each as a canonical member plus a `member_sources` alias (external key = person slug, so legacy `/person/x` and current `/mps-performance/.../x` URLs resolve to one row), then runs two bulk operations: `link_speakers_to_members` (name-normalized matching: lowercase, whitespace-collapsed) and `link_bill_sponsors_to_members`.
- `ingest_member_profiles(concurrency)` (`--import-profiles`): fetches each stored member's profile page (photo, biography, party, positions, committees, speech statistics) and updates via COALESCE — existing values are never overwritten, so the pass is safely re-runnable.

Both are audited in `ingestion_runs` under `mzalendo-current` with the same accounting rules as sittings.

## Dry runs

`--dry-run` fetches, parses, extracts, and resolves every sitting — the network and parser work is real — but writes no canonical or derived data. It still applies migrations and still writes its `ingestion_runs` audit rows, so a rehearsal leaves a truthful record without touching data.

## Scheduled runs (CI)

`.github/workflows/ingest.yml` runs this pipeline on a cron — the 1st and 15th of each month at 04:00 UTC (roughly every two weeks), plus manual `workflow_dispatch` with optional `start_date`/`end_date` inputs. It reuses the enrichment workflow's `ENRICH_DATABASE_URL` secret for the database, so there is nothing extra to configure. Each run is a full idempotent pass: sittings first (already-ingested ones skipped), then the members import, each phase reported independently — a transient failure in one does not stop the other, but the job still fails closed rather than claiming completeness, and the next scheduled run retries the stragglers.

## Run accounting invariants

`IngestionRunCompletion::validate()` (in `store.rs`) rejects, and unit tests pin:

- `processed = succeeded + skipped + failed` and `processed <= discovered` — exactly one terminal outcome per discovered item.
- A `succeeded` run must have no failures and no error message.
- A `failed` run means discovery failed or every discovered item failed; anything in between is `partial`.

Inspect recent runs with the SQL in the [ingest README runbook](../crates/odnelazm-ingest/README.md#run-interpretation). An external PDF listing shows up as skipped with reason `unsupported_external_pdf` and still makes the run `partial`.
