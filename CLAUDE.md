# CLAUDE.md

Backfeed: a self-hosted Rust service that turns websites into full-text RSS feeds for FreshRSS. The spec is [docs/SPEC.md](docs/SPEC.md) and it is the single source of truth for architecture, schema, settings and milestones. Read the section you are working in before you write code, and say so when the spec and a request disagree.

This file overrides the global CLAUDE.md for review and testing. Everything else in the global file still holds.

## Reviews run on Sonnet

This is a hobby project on a personal token budget, so reviews buy only what a cheap pass catches.

- Spawn every review agent with `model: "sonnet"`, including `llm-conf:reviewer` and `llm-conf:code-review`. The `model` argument overrides the agent's pinned Opus, so pass it on every call.
- Run `/code-review` at `low` or `medium`. The `high`, `xhigh`, `max` and `ultra` levels stay unused here, even when a change feels large.
- One reviewer per round. Split a big change into smaller rounds instead of fanning out to several agents.
- Two rounds at most. Record what is left as a TODO in the PR body or an issue and move on.
- Review only the diff. A whole-file or whole-crate read-through is out of budget.

## Tests are the bare minimum

Cover the logic that is easy to get silently wrong and leave the rest to running the service.

- Test only these: URL normalization, date parsing, the content filters, and both release lanes against a mocked clock. The spec's Testing section names them.
- One test per behavior, table-driven where the cases are a list. Skip the happy-path test that only restates the type signature.
- Reach for `cargo check` while iterating and `cargo test` once a unit of work is done.
- Integration tests start at M3 and run against saved HTML and API fixtures on disk.
- Coverage numbers, mocking frameworks and property-based testing are out of scope until a bug asks for them.
- A bug gets one failing test that pins it, then the fix.

## Logs and data

`./log/` holds local run logs at DEBUG and is gitignored. The SQLite file lives under `BACKFEED_DATA_DIR` (`/data` in Docker, `./data` locally) and is also gitignored. Never commit either.
