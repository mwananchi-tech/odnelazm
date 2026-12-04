# AI policy

How AI tools are used to build msingi, and how msingi uses AI on parliamentary data. It applies to everyone who contributes: maintainers, outside contributors, and coding agents working on their behalf.

## Using AI to contribute

AI coding tools and agents are welcome here. Much of this codebase was written with their help. The rules are about who answers for the work.

- **A person owns every change.** The human who opens or merges a PR is its author and is responsible for it. Read and understand every line before asking for review. "The AI wrote it" is not an answer to a review comment.
- **Understand the codebase before changing it.** Read [AGENTS.md](AGENTS.md), the docs in [docs/](docs/), and the code around your change before you or your agent write anything. Follow the patterns already here: the store traits, raw `sqlx` queries with `.persistent(false)`, idempotent migrations, deactivate-don't-delete reconciliation, and fixture-based parser tests. Do not let a tool invent a parallel way of doing something the codebase already does. If a pattern seems wrong, raise it in an issue first instead of working around it.
- **No AI co-authors.** Commits and PRs carry human authors only. Do not add `Co-authored-by` lines for AI tools: GitHub turns them into repository contributors. CI rejects any commit with an Anthropic or OpenAI co-author line. In Claude Code, set `"attribution": {"commit": "", "pr": ""}` in your settings.
- **Say when it matters.** If an AI tool wrote most of a change, or a non-obvious part of it, say so in the PR description so reviewers know where to look harder. Routine help (completion, refactors, test scaffolding) needs no mention.
- **Same bar for everyone.** AI-written code meets the same standards as any other: `make check` passes, tests cover the change, and the architecture invariants in [AGENTS.md](AGENTS.md) hold. Generated code that nobody can explain gets rejected, however well it works.
- **Check what it claims.** Verify APIs, crate features and versions against the real source. Do not ship a dependency, flag or endpoint because a model said it exists.
- **Licence.** Contributions are GPL-3.0. Do not submit output that reproduces code under an incompatible licence.

## Coding agents

Agents follow [AGENTS.md](AGENTS.md) and act only on a maintainer's instruction.

- **A maintainer approves before anything leaves the machine.** That covers merging to `main`, pushing to someone else's branch, and publishing anything.
- **Destructive or shared actions need explicit approval each time.** That covers force-pushes and history rewrites, changes to repository rules or secrets, writes to the production database, and deleting branches, data or artifacts. Approval for one action does not carry over to the next.
- **Agents report what actually happened.** Failed checks, skipped steps and anything unverified are stated plainly, not smoothed over.
- **Issues and PR text written by an agent are reviewed by a person** before they are posted under a maintainer's name.

## Secrets and data

- Never paste credentials, API keys, `.env` files or production connection strings into an AI tool or prompt.
- Do not send private or personal data to an AI provider. Hansard transcripts and member profiles are public records and fine to process. Anything else (user data, private correspondence, unpublished material) is not.
- Use providers whose terms allow our use. The enrichment pipeline is provider-agnostic; see [docs/enrichment.md](docs/enrichment.md).

## AI in msingi itself

msingi uses language models to enrich the public parliamentary record. The record stays the source of truth.

- **Summaries are labelled.** Every AI summary stores the model that wrote it, and Bunge Hub shows that model next to the text. Summaries are never presented as the official record.
- **Prompts forbid invention.** Summary prompts tell the model to stay within the transcript and not to add facts. The full transcript is always one click away.
- **Machines decide only what can be checked.** Facts with a source of truth (bill stages, member standings, video timestamps, bill names) come from deterministic code that reads that source. A model never decides them. Where code cannot be sure, it records nothing rather than guess.
- **News links are judged, not scraped blindly.** The `news` target asks a model which collected stories are about a bill or topic, and keeps only those. We store the headline, outlet, date and link, never article text.
- **Summaries are never destroyed.** Ingestion marks a summary stale when its input changes. It is regenerated, not deleted, and the model behind each version is recorded.
- **Mistakes get fixed at the source.** If a summary or news link is wrong, report it on GitHub. We fix the prompt, the input or the matching rule, not just the one row.
