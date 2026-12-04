# AGENTS.md

Guide for coding agents (and humans) working in this repository. It documents the development process: commands, style, testing, architecture invariants, and where the deeper docs live.

## What this repo is

`msingi` (formerly `odnelazm`) is a Rust workspace that collects, parses, and serves **records of the Parliament of Kenya** (National Assembly and Senate) from several sources: [mzalendo.com](https://mzalendo.com) (current and archive), official Parliament PDFs on parliament.go.ke, Parliament's YouTube streams, Kenyan news outlets' RSS feeds, and LLM enrichment. See the README for the source table. It powers a CLI, an MCP server for LLM clients, and a PostgreSQL ingestion + AI-enrichment pipeline that is the data backend for [Bunge Hub](https://github.com/mwananchi-tech/bunge-hub).

## Repository map

```
crates/
  msingi/          Core scraper/parser library
    src/archive/     Old site: info.mzalendo.com (pre-2013-03-28), HTML parsing
    src/current/     Current site: mzalendo.com — listing scraper + in-process PDF extraction
    src/unified/     HansardScraper facade: automatic source routing + merged queries
    fixtures/        Saved HTML/PDF pages used by offline parser tests
  msingi-cli/      `msingi` binary: sittings/sitting/members/all-members/profile, JSON/CSV/Parquet
  msingi-mcp/      MCP server (stdio: mcp-local, HTTP/SSE: mcp-web)
  msingi-ingest/   `msingi-pipeline` binary: ingest + enrich, PostgreSQL store
    migrations/      Idempotent SQL migrations (see "Database" below)
    tests/            #[ignore]d DB integration tests
docs/                Deep-dives: ingestion.md, enrichment.md
monitoring/          Prometheus + Grafana provisioning (make metrics-up)
.spec*.md            Scratch planning docs at the repo root — not canonical documentation.
                    .spec.current.TODOs.md tracks open feature TODOs (voting patterns, committees).
```

## Commands

| Command | Purpose |
|---|---|
| `make check` | The quality gate — mirrors CI exactly: `cargo fmt --all -- --check`, `cargo clippy -- -D warnings`, `cargo test --no-fail-fast`. Run before pushing; CI runs the same three steps. |
| `make fmt` | Fix formatting in place. |
| `cargo build -p msingi-ingest --release` | Build the pipeline (`make build`). |
| `cargo run -p msingi-cli -- sittings --help` | Run the CLI. |
| `cargo run -p msingi-mcp --bin mcp-local` | Run the MCP stdio server (`mcp-web` for HTTP/SSE). |
| `make ingest START_DATE=… END_DATE=…` | Scrape and store sittings (see Makefile for all variables). |
| `make enrich-all MODEL=… METRICS_URL=http://localhost:9091` | Generate all AI summaries via LM Studio or any OpenAI-compatible provider (`LLM_URL`, `LLM_API_KEY`). |
| `make metrics-up` / `metrics-down` | Local Prometheus/Pushgateway/Grafana stack. |
| `make db-pull` / `db-push` | Destructive local↔cloud Postgres sync (`CLOUD_DATABASE_URL` required). |

Useful ignored-test invocations:

```bash
MSINGI_TEST_DATABASE_URL=postgres://msingi:msingi@localhost:5432/msingi \
  cargo test -p msingi-ingest --test reconciliation -- --ignored
```

## Code style and enforcement

- **rustfmt with default settings** (no rustfmt.toml) and **clippy with `-D warnings`** are enforced by CI (`.github/workflows/rust-checks.yaml`). `make check` runs both plus the test suite locally. All formatting disputes end at `cargo fmt`.
- **Unused dependencies are build failures.** Every crate sets `[lints.cargo] unused_dependencies = "deny"`. It's compiler-based and catches orphaned dependencies that nothing else in the package's tree pulls in. Caveat: a dep that is unused in our code but reachable transitively (via another dependency) is deliberately skipped to avoid false positives — catch those with a periodic `cargo machete` sweep. If a dependency exists only to activate a feature or pin a transitive version, move it to `target.'cfg(false)'.dependencies` instead of removing it (the escape hatch the Cargo lints docs recommend).
- **The Rust version is pinned in `rust-toolchain.toml`** (rustup enforces it locally and auto-installs if missing). CI passes the same exact pin to `dtolnay/rust-toolchain@v1` as a `toolchain:` input (with `components: rustfmt, clippy` — the action's version refs resolve to x.y.0 toolchains without those), and the MCP `Dockerfile` tracks the minor (`FROM rust:<minor>`). Bump the toml, the workflow input, and the Dockerfile minor together, and keep it ≥1.100 for `[lints.cargo]`. `audit.yml` intentionally floats on stable (it only reads `Cargo.lock`).
- **Edition 2024** across the workspace — let-else and let-chains are used freely; prefer them over nested matches when they read better.
- Errors: `thiserror` derive enums (`ScraperError`, `IngestError`, …). Library code returns `Result<T, OwnError>`; binaries map errors to `log::error!` + `process::exit(1)`.
- Pluggable behaviour is expressed as `#[async_trait]` traits implemented by `PostgresStore`/`ChatCompletionsSummarizer` etc.: `DataStore`, `Summarizer`, `Embedder`, `MetricsSink`. Wire them with the `with_*` builder methods on `IngestPipeline` rather than adding constructor flags.
- SQL goes through `sqlx` as raw query strings. **Every query sets `.persistent(false)`** — required for compatibility with pooled connection poolers (see commit e447d02); don't drop it.
- Regexes are module-level `LazyLock<Regex>` statics with a `.expect("invalid … regex")`.
- Types exposed to MCP derive `schemars::JsonSchema` and `Serialize`/`Deserialize` with `#[serde(rename_all = "snake_case")]` where snake_case output matters.
- **The raw_json TypeScript contract is generated, never hand-written.** The unified sitting/section/subsection/contribution structs derive `ts_rs::TS`; `cargo test` regenerates `crates/msingi/bindings/` (camelCase, matching what Bunge Hub reads through its postgres.js camel transform), CI fails if the committed bindings drift from the structs, and `make sync-types` regenerates and copies them into Bunge Hub. The `msingi-typegen` binary does the same export standalone (`cargo install --git https://github.com/mwananchi-tech/msingi --bin msingi-typegen`), which is how Bunge Hub regenerates from source without a local checkout. A struct change is not done until the bindings are regenerated, committed, and synced. The enricher's `transcript_to_text` reads the stored snake_case form — those are two different views of the same contract; change both or neither.
- Public items carry `///` doc comments; tests live inline in `#[cfg(test)] mod tests` at the bottom of the file they test.

## Testing conventions

- `cargo test` must pass **offline**. Parser work is tested against saved pages in `crates/msingi/fixtures/` — when the source site changes format, save a new fixture there and test against it rather than hitting the live site.
- Database integration tests in `crates/msingi-ingest/tests/` are `#[ignore]`d and run only when `MSINGI_TEST_DATABASE_URL` is set **and equals** `postgres://msingi:msingi@localhost:5432/msingi` (a deliberate guard against running against anything but the local Dockerized DB). They take a Postgres advisory lock so they don't stomp each other, and they assert real invariants (reconciliation idempotency, summary preservation, ingestion-run accounting).
- One extractor smoke test soft-skips unless `/tmp/current_sitting.json` exists.
- When you touch pipeline accounting, reconciliation, or source identity, the unit tests in `pipeline.rs` and `store.rs` are the spec — keep them passing and extend them in kind.

## Architecture invariants

These are the load-bearing decisions. Check them before changing ingest/store code:

1. **Source routing.** Archive (`info.mzalendo.com`) serves sittings before 2013-03-28, current (`mzalendo.com`) on/after; ranges spanning the cutoff query both in parallel and merge. Routing lives in `unified/scraper.rs` (`ListingRoute`) and is duplicated for audit purposes in `pipeline.rs` (`sitting_source_keys`). Keep them consistent.
2. **Canonical + source-alias identity.** `sittings`/`members` are canonical; per-source identity lives in `sitting_sources`/`member_sources`. A new URL for an existing entity must resolve to the existing canonical row — never create a second one. Identity matching prefers an external key (document id / person slug) over normalized URL. Source namespaces stay separate (archive ≠ current).
3. **Transactional reconciliation, deactivate-don't-delete.** A sitting refresh deactivates all sitting-scoped derived rows first, then writes the new snapshot, all in one transaction. Missing rows keep `active = false` (never deleted). Readers must filter on `active`.
4. **AI summaries are never destroyed by ingestion.** Changed summary input sets `*_stale_at`; enrichment replaces the text, records the model and input hash, clears the stale flag. Inactive rows keep their summaries for audit.
5. **Fail closed on unsupported items.** Listings that are external PDFs are recorded `unsupported_external_pdf`, make the run `partial`, and exit non-zero. Don't "fix" this by silently claiming completeness.
6. **Ingestion-run accounting.** Every run satisfies `processed = succeeded + skipped + failed`, `processed <= discovered`, and a `succeeded` run has no failure metadata. Enforced by `IngestionRunCompletion::validate()`; `ingestion_runs` rows are written even for dry runs and crashes leave a `running` row.

Ingestion and enrichment flows are documented in depth in [docs/ingestion.md](docs/ingestion.md) and [docs/enrichment.md](docs/enrichment.md). Read those before modifying `msingi-ingest`.

## Database

- PostgreSQL 14+; migrations are plain SQL in `crates/msingi-ingest/migrations/`, numbered 4-digit ascending.
- **A new migration file is not enough.** Migrations are embedded via `include_str!` into the `MIGRATIONS` const in `crates/msingi-ingest/src/postgres.rs` and executed together with `sqlx::raw_sql` on **every** pipeline startup. To add one: create the file, then append it to the `MIGRATIONS` concat (and, where tests assert on it, the matching `#[cfg(test)] const`). It must be idempotent (`IF NOT EXISTS`, `ON CONFLICT`).
- `0003_dedupe_speakers.sql` is deliberately **excluded** from the runtime list: it is a one-shot destructive dedupe. Do not re-add it.
- Before schema or ingestion work against real data, follow the backup/migration runbook in [crates/msingi-ingest/README.md](crates/msingi-ingest/README.md#canonical-data-migration-runbook) — verified `pg_dump`, ordered additive migrations, bounded dry-run first, verification SQL before/after.
- Local DB: `docker compose -f ../bunge-hub/compose.yml up -d --wait postgres`, then `postgres://msingi:msingi@localhost:5432/msingi`.

## Commits, PRs, CI

- **Contribution workflow is in [CONTRIBUTING.md](CONTRIBUTING.md); AI use follows [AI_POLICY.md](AI_POLICY.md)**: a person owns every change, no AI `Co-authored-by` lines (CI rejects them), and destructive or shared actions need a maintainer's explicit approval each time.
- **Conventional commits**: `feat:`, `fix:`, `docs:`, `chore:`, `refactor:` — history is consistently prefixed, and merged PRs append the PR number (`feat: ingest current Hansards from PDFs (#95)`).
- Work lands through PRs into `main` (squash-merged). Dependabot handles dependency bumps; don't hand-roll them.
- CI on push/PR to `main` runs `cargo test --no-fail-fast`, `cargo fmt --all -- --check`, `cargo clippy -- -D warnings`. A weekly `cargo audit` opens an issue on critical vulnerabilities.
- PR checks (`rust-checks.yaml`) must stay hermetic: no network, LLM, or DB to pass. The intentional exceptions are the **scheduled crons**: `enrich.yml` (daily 03:00 UTC, plus manual dispatch — enrichment against the prod database and LLM providers; provider- and URL-agnostic with two slots plus a last-resort provider, all via repository secrets/variables prefixed `ENRICH_*`) `ingest.yml` (1st and 15th of each month at 04:00 UTC, plus manual dispatch with a date range — the mzalendo scrape into the prod database, reusing the shared `ENRICH_DATABASE_URL` secret), `news-feeds.yml` (every three hours — reads Kenyan outlets' RSS feeds into `news_articles`, no LLM, same secret), and `mzalendo-refresh.yml` (Mondays and Thursdays at 02:00 UTC — the no-LLM targets that re-read mzalendo: `bill-stages`, `bill-documents`, `bill-names`, `standings`; same secret). All of them exit with a notice when unconfigured, are idempotent, and never run on PRs.

## Working with the live site

mzalendo.com is a third-party source: default ingest concurrency is 4 and tests use fixtures, not the network. When a page format breaks the parsers, the fix loop is: save the page as a fixture → reproduce against the fixture → patch the parser → add/extend the fixture test. Scrapers live in `crates/msingi/src/{current,archive,unified}`; PDF extraction in `src/current/pdf.rs` rejects pages requiring OCR rather than guessing.
