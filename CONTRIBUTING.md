# Contributing to msingi

Thanks for helping make Kenya's parliamentary record easier to use. This guide covers how to get set up, how changes land, and what a good PR looks like. The deeper reference is [AGENTS.md](AGENTS.md), which documents commands, conventions and the architecture invariants in detail.

If you use AI tools or coding agents, read the [AI policy](AI_POLICY.md) before you start. It applies to every contribution.

## Before you start

- **Learn the code you are changing.** Read [AGENTS.md](AGENTS.md), and for pipeline work [docs/ingestion.md](docs/ingestion.md) and [docs/enrichment.md](docs/enrichment.md). Follow the patterns already in the codebase rather than adding a second way of doing the same thing.
- **Open an issue first for anything bigger than a small fix**: a new enrichment target, a schema change, a new data source. Agreeing on the approach first saves a rewrite.
- **Using AI tools?** Follow [AI_POLICY.md](AI_POLICY.md). In short: you own and understand every line you submit, you mention substantial AI work in the PR, and commits carry no AI co-author lines.

## Setup

You need the Rust toolchain (the version is pinned in `rust-toolchain.toml`, and rustup installs it for you) and Docker for the local database.

```bash
git clone git@github.com:mwananchi-tech/msingi.git
cd msingi
make check   # fmt, clippy and tests, exactly as CI runs them
```

`make check` needs no network, database or LLM. For pipeline work, start the local PostgreSQL from a sibling [bunge-hub](https://github.com/mwananchi-tech/bunge-hub) checkout:

```bash
docker compose -f ../bunge-hub/compose.yml up -d --wait postgres
# postgres://msingi:msingi@localhost:5432/msingi
```

Then see the [ingest README](crates/msingi-ingest/README.md) and the `Makefile` for `make ingest` and the `make enrich-*` targets. Enrichment needs an OpenAI-compatible LLM endpoint; a local LM Studio works.

## Making a change

1. Branch from `main` with a short descriptive name (`fix/…`, `feat/…`, `docs/…`).
2. Keep the change focused. One concern per PR is easier to review and to revert.
3. Add or extend tests in kind:
   - parser changes get a saved page in `crates/msingi/fixtures/` and a test against it, never a live request;
   - pipeline accounting, reconciliation and source identity changes extend the unit tests in `pipeline.rs` and `store.rs`;
   - database behaviour goes in the `#[ignore]`d integration tests under `crates/msingi-ingest/tests/`.
4. A new migration goes in `crates/msingi-ingest/migrations/`, must be idempotent, and must be added to the `MIGRATIONS` list in `postgres.rs`.
5. A change to the transcript structs is not done until the TypeScript bindings are regenerated and committed (`cargo test` regenerates them).
6. Update the docs that describe what you changed (`docs/`, crate READMEs, `AGENTS.md`).
7. Run `make check` before pushing.
8. If an AI tool or agent helped, check the change against [AI_POLICY.md](AI_POLICY.md) before you open the PR.

## Commits and pull requests

- Use [conventional commits](https://www.conventionalcommits.org/): `feat:`, `fix:`, `docs:`, `chore:`, `refactor:`, `ci:`.
- Write the PR description for the reviewer: what changed and why in the first paragraph, then the details, then how you tested it. Say plainly what you did not test.
- CI (**Rust Checks**) must pass. It runs tests, formatting, clippy, a bindings drift check, and rejects AI co-author lines. `main` requires it.
- PRs are squash-merged by a maintainer. Dependabot handles dependency bumps, so please do not open manual version bumps.

## Working with live sources and data

- mzalendo.com is a third-party site. Keep ingest concurrency at the default and test against fixtures, not the live site.
- Never commit secrets, `.env` files or database dumps.
- The production database is maintainer-only. Do all development against your local database.

## Reporting problems

- Bugs and data errors (a misparsed sitting, a wrong summary, a bad news link): [open an issue](https://github.com/mwananchi-tech/msingi/issues/new) with the sitting, bill or member and what you expected.
- Security issues: please do not open a public issue. Contact a maintainer privately instead.

## Licence

By contributing you agree that your contributions are licensed under the [GPL-3.0](LICENSE).
