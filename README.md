# Backfeed

A self-hosted Rust service that turns websites into full-text RSS feeds for FreshRSS. One source is one section of one site, and it becomes one feed whose items carry the whole article body. Old articles are released at a set pace from the oldest, and new articles are released as soon as they appear.

Runs as a single binary with an embedded SQLite database, deployed as a Docker stack on TrueNAS Dockge alongside FreshRSS.

## Status

M1 works end to end against the live MTG story archive. [docs/SPEC.md](docs/SPEC.md) holds the full system spec and the milestone list.

- M1 done: sitemap and listing discovery, extraction, content filters, `pdf_mode`, both release lanes, the ticker, `/feeds/{slug}.xml`, OPML, retries with backoff, auto-pause, ETag and 304, guid epochs, the Dockerfile and the GHCR workflow. Sources come from a seed TOML file, and a read-only dashboard lists them.
- M2 next: the add-source wizard with live preview, the Source detail tabs, and the settings page.
- M3: a backup download and the optional Wayback discoverer are the remaining items.
- M4: Phase 2 link feeds for RSS/Atom and Hacker News.

Two spec deviations, both reversible. The code is one crate with a module per spec crate rather than a Cargo workspace, which keeps the build fast and leaves the same seams. The UI is a read-only dashboard built from a string template rather than askama and htmx, which arrives with the wizard in M2.

## Layout

One crate, one module per crate the spec names.

| Module | Holds |
| --- | --- |
| [src/core.rs](src/core.rs) | Domain types, settings structs, and the four pipeline traits |
| [src/store.rs](src/store.rs) | Every SQLite query, plus the migration runner |
| [src/fetch.rs](src/fetch.rs) | The HTTP client, the per-host token bucket, the robots.txt cache |
| [src/extract.rs](src/extract.rs) | The extraction pipeline over a Readability pass |
| [src/filter.rs](src/filter.rs) | Content filters, cheapest first |
| [src/discover/](src/discover/) | The discoverer registry, sitemap and listing |
| [src/release.rs](src/release.rs) | The two lane policies and the ticker |
| [src/feed.rs](src/feed.rs) | The RSS and OPML writers |
| [src/web.rs](src/web.rs) | axum routes, the dashboard, the JSON API |
| [src/worker.rs](src/worker.rs) | The job runner |

## Local use

```
cp sources.example.toml data/sources.toml   # edit it, then
cargo run
```

The seed file is how a source gets in until the wizard lands. The SQLite file goes under `./data` and run logs under `./log`. Both are gitignored. `BACKFEED_DATA_DIR` moves the data directory, and the other environment variables are in the Deployment section of the spec.

## Conventions

[CLAUDE.md](CLAUDE.md) carries the agent instructions for this repo. Commits pass a gitleaks pre-commit hook, so run `pre-commit install` once after cloning.
