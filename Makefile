DATABASE_URL      ?= postgres://odnelazm:odnelazm@localhost:5432/odnelazm
CLOUD_DATABASE_URL ?=
METRICS_URL       ?=
MODEL        ?= google/gemma-4-e4b
CONCURRENCY  ?= 1
BATCH        ?= 10
START_DATE   ?= 2022-09-01
END_DATE     ?= $(shell date +%Y-%m-%d)
PARLIAMENT   ?= 13th-parliament

# Optional: point enrich targets at any OpenAI-compatible provider instead of
# local LM Studio. e.g. make enrich-all LLM_URL=https://openrouter.ai/api/v1 \
# LLM_API_KEY=sk-... MODEL=qwen/qwen3.5-9b
# LLM_FALLBACK_URL/LLM_FALLBACK_MODEL/LLM_FALLBACK_API_KEY add a last-resort
# provider, tried only after the primary's whole model chain fails. All three
# must be set together (the pipeline warns and ignores partial configuration).
LLM_URL     ?=
LLM_API_KEY ?=
LLM_FALLBACK_URL     ?=
LLM_FALLBACK_MODEL   ?=
LLM_FALLBACK_API_KEY ?=
ENRICH_FLAGS = $(if $(LLM_URL),--llm-url $(LLM_URL),) $(if $(LLM_API_KEY),--api-key $(LLM_API_KEY),) \
               $(if $(LLM_FALLBACK_URL),--fallback-llm-url $(LLM_FALLBACK_URL),) \
               $(if $(LLM_FALLBACK_MODEL),--fallback-model $(LLM_FALLBACK_MODEL),) \
               $(if $(LLM_FALLBACK_API_KEY),--fallback-api-key $(LLM_FALLBACK_API_KEY),)

PIPELINE = ./target/release/odnelazm-pipeline

# Local configuration: a gitignored .env at the repo root is loaded
# automatically (DATABASE_URL, LLM_URL, LLM_API_KEY, MODEL). Never commit it.
-include .env
export DATABASE_URL
export LLM_API_KEY

PIPELINE_FLAGS = --database-url $(DATABASE_URL) $(if $(METRICS_URL),--metrics-url $(METRICS_URL),)

.PHONY: build check fmt sync-types ingest ingest-with-profiles enrich-bill-mentions enrich-bill-journeys \
        enrich-bill-speakers enrich-topics enrich-topic-speakers enrich-sittings \
        enrich-youtube enrich-standings enrich-bill-stages enrich-bill-documents enrich-bill-names \
        enrich-news-feeds enrich-news \
        enrich-all \
        db-pull db-push \
        metrics-up metrics-down metrics-logs

build:
	cargo build -p odnelazm-ingest --release

## Quality

# Mirrors CI (.github/workflows/rust-checks.yaml). Run before pushing.
check:
	cargo fmt --all -- --check
	cargo clippy -- -D warnings
	cargo test --no-fail-fast

fmt:
	cargo fmt --all

## Types

# Regenerate the TypeScript bindings for the raw_json contract and copy
# them into Bunge Hub. Struct changes in odnelazm are the source of truth:
# the odnelazm-typegen binary regenerates bindings/, CI fails if the
# committed bindings drift, and this target propagates them to the web app.
sync-types:
	cargo run -p odnelazm --bin odnelazm-typegen -- crates/odnelazm/bindings
	mkdir -p ../bunge-hub/app/types/generated
	cp crates/odnelazm/bindings/*.ts ../bunge-hub/app/types/generated/
	@echo "Synced bindings to ../bunge-hub/app/types/generated/"

## Ingestion

ingest: build
	$(PIPELINE) $(PIPELINE_FLAGS) ingest \
		--start-date $(START_DATE) \
		--end-date $(END_DATE) \
		--parliament $(PARLIAMENT)

ingest-with-profiles: build
	$(PIPELINE) $(PIPELINE_FLAGS) ingest \
		--start-date $(START_DATE) \
		--end-date $(END_DATE) \
		--parliament $(PARLIAMENT) \
		--import-profiles

## Enrichment

enrich-bill-mentions: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich bill-mentions \
		--model $(MODEL) \
		--concurrency $(CONCURRENCY) \
		--batch $(BATCH) $(ENRICH_FLAGS)

enrich-bill-journeys: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich bill-journeys \
		--model $(MODEL) \
		--concurrency $(CONCURRENCY) \
		--batch $(BATCH) $(ENRICH_FLAGS)

enrich-bill-speakers: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich bill-speakers \
		--model $(MODEL) \
		--concurrency $(CONCURRENCY) \
		--batch $(BATCH) $(ENRICH_FLAGS)

enrich-topics: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich topics \
		--model $(MODEL) \
		--concurrency $(CONCURRENCY) \
		--batch $(BATCH) $(ENRICH_FLAGS)

enrich-topic-speakers: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich topic-speakers \
		--model $(MODEL) \
		--concurrency $(CONCURRENCY) \
		--batch $(BATCH) $(ENRICH_FLAGS)

enrich-sittings: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich sittings \
		--model $(MODEL) \
		--concurrency $(CONCURRENCY) \
		--batch $(BATCH) $(ENRICH_FLAGS)

enrich-youtube: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich youtube

# Member standing facts (deceased, resigned, recalled, term ended) come from
# profile pages, so this target needs no LLM. It covers departed members too.
enrich-standings: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich standings --concurrency $(CONCURRENCY)

# Bill stages (signed into law, passed, withdrawn) come from the bill tracker,
# so this target needs no LLM either.
enrich-bill-stages: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich bill-stages --concurrency $(CONCURRENCY)

# The parliament.go.ke file each bill's tracker page links: the bill's own
# text for most, the Bills Tracker PDF for the rest. No LLM.
enrich-bill-documents: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich bill-documents --concurrency $(CONCURRENCY)

# Bill names: strip the procedural heading Hansard used and take the tracker's
# official title where it agrees, then fold the duplicate rows into one bill.
# No LLM.
enrich-bill-names: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich bill-names --concurrency $(CONCURRENCY)

# Stories from Kenyan outlets' RSS feeds. No LLM. Feeds only hold the last
# day or so, so this runs every few hours in CI.
enrich-news-feeds: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich news-feeds

# Collect stories, then match bills and topics against them; the model keeps
# the stories about each one. NEWS_LIMIT caps the bills and topics checked.
NEWS_LIMIT ?= 300
enrich-news: build
	$(PIPELINE) $(PIPELINE_FLAGS) enrich news \
		--model $(MODEL) \
		--news-limit $(NEWS_LIMIT) $(ENRICH_FLAGS)

enrich-all: enrich-youtube enrich-standings enrich-bill-stages enrich-bill-documents \
            enrich-bill-names \
            enrich-bill-mentions \
            enrich-bill-journeys enrich-bill-speakers enrich-topics enrich-topic-speakers \
            enrich-sittings enrich-news

## DB sync

db-pull:
	@if [ -z "$(CLOUD_DATABASE_URL)" ]; then echo "CLOUD_DATABASE_URL is not set"; exit 1; fi
	@echo "Dumping schema from cloud..."
	docker run --rm --network host postgres:17-alpine \
	  pg_dump "$(CLOUD_DATABASE_URL)" --no-owner --no-acl --schema-only \
	  > /tmp/odnelazm_cloud_schema.sql
	@echo "Dumping data from cloud..."
	docker run --rm --network host postgres:17-alpine \
	  pg_dump "$(CLOUD_DATABASE_URL)" --no-owner --no-acl --data-only \
	  > /tmp/odnelazm_cloud_data.sql
	@echo "Resetting local DB..."
	docker exec odnelazm-pg psql -U odnelazm -d odnelazm \
	  -c "DROP SCHEMA public CASCADE; CREATE SCHEMA public;"
	@echo "Applying schema..."
	docker exec -i odnelazm-pg psql -U odnelazm -d odnelazm < /tmp/odnelazm_cloud_schema.sql
	@echo "Applying data..."
	docker exec -i odnelazm-pg psql -U odnelazm -d odnelazm < /tmp/odnelazm_cloud_data.sql
	@echo "Done."

db-push:
	@if [ -z "$(CLOUD_DATABASE_URL)" ]; then echo "CLOUD_DATABASE_URL is not set"; exit 1; fi
	@echo "Dumping schema from local..."
	docker exec odnelazm-pg pg_dump -U odnelazm -d odnelazm --no-owner --no-acl --schema-only \
	  -f /tmp/odnelazm_local_schema.sql
	@echo "Dumping data from local..."
	docker exec odnelazm-pg pg_dump -U odnelazm -d odnelazm --no-owner --no-acl --data-only \
	  -f /tmp/odnelazm_local_data.sql
	@echo "Resetting cloud DB..."
	docker run --rm --network host postgres:17-alpine \
	  psql "$(CLOUD_DATABASE_URL)" -c "DROP SCHEMA public CASCADE; CREATE SCHEMA public;" \
	  -c "CREATE OR REPLACE FUNCTION public.uuid_generate_v4() RETURNS uuid LANGUAGE sql AS \$\$SELECT gen_random_uuid();\$\$;"
	@echo "Applying schema..."
	docker run --rm --network host -v /tmp:/tmp postgres:17-alpine \
	  psql "$(CLOUD_DATABASE_URL)" -f /tmp/odnelazm_local_schema.sql
	@echo "Applying data..."
	docker run --rm --network host -v /tmp:/tmp postgres:17-alpine \
	  psql "$(CLOUD_DATABASE_URL)" -f /tmp/odnelazm_local_data.sql
	@echo "Done."

## Metrics stack

metrics-up:
	docker compose -f docker-compose.metrics.yml up -d
	@echo "Pushgateway: http://localhost:9091"
	@echo "Prometheus:  http://localhost:9090"
	@echo "Grafana:     http://localhost:3001"

metrics-down:
	docker compose -f docker-compose.metrics.yml down

metrics-logs:
	docker compose -f docker-compose.metrics.yml logs -f
