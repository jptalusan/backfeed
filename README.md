# Backfeed

A self-hosted Rust service that turns websites into full-text RSS feeds for FreshRSS. One source is one section of one site, and it becomes one feed whose items carry the whole article body. Old articles are released at a set pace from the oldest, and new articles are released as soon as they appear.

Runs as a single binary with an embedded SQLite database, deployed as a Docker stack on TrueNAS Dockge alongside FreshRSS.

## Status

M1 works end to end against the live MTG story archive. [docs/SPEC.md](docs/SPEC.md) holds the full system spec and the milestone list.

- M1 done: sitemap and listing discovery, extraction, content filters, `pdf_mode`, both release lanes, the ticker, `/feeds/{slug}.xml`, OPML, retries with backoff, auto-pause, ETag and 304, guid epochs, `catch_up`, the Dockerfile and the GHCR workflow.
- M2 first pass done: a source is added from the browser with a live preview and no file edit, the dashboard has pause, resume, release now, re-crawl and reset buttons, and the API answers `POST /api/preview`, `POST /api/sources` and `GET` / `PATCH` / `DELETE` on a source. The seed TOML file still works.
- M2 remaining: the source detail page with the Queue, Released, Filtered and Failed tabs, the article row actions, and the settings page with the editable domain blocklist.
- M3: `finish_by`, `crawl_budget_min`, a backup download, and the optional Wayback discoverer.
- M4: Phase 2 link feeds for RSS/Atom and Hacker News.

Two spec deviations, both reversible. The code is one crate with a module per spec crate rather than a Cargo workspace, which keeps the build fast and leaves the same seams. The pages are hand-rolled string templates with htmx rather than askama with htmx, so there is one rendering approach while the page count is small.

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
| [src/web.rs](src/web.rs) | axum routes, the dashboard, the add page, the JSON API |
| [src/preview.rs](src/preview.rs) | The dry run behind the add page, which saves nothing |
| [src/forms.rs](src/forms.rs) | Maps the add form's flat fields onto the settings structs |
| [src/slug.rs](src/slug.rs) | Slug generation, since a slug is in the feed URL |
| [src/worker.rs](src/worker.rs) | The job runner |

## Local use

```
cargo run
```

Then open http://127.0.0.1:8080 and press Add a source. Paste a site section URL, press Preview to see the strategy it found, the first ten articles and one rendered article, then save.

Set `path_prefix` to the path the articles share. A sitemap lists index and tag pages beside the articles, and without a prefix those arrive as articles full of links.

`data/sources.toml` still works and is read on every start, which is how a fresh container gets its first source. Copy `sources.example.toml` to start from. The SQLite file goes under `./data` and run logs under `./log`, and both are gitignored. `BACKFEED_DATA_DIR` moves the data directory, and the other environment variables are in the Deployment section of the spec.

## Reaching it

There is no password by default, so anyone who can reach the port can add a source, and the preview will fetch any URL the server can reach on their behalf. Keep it on the LAN, and set `BACKFEED_ADMIN_PASSWORD` to put the UI and the API behind HTTP basic auth. Feeds stay open either way so FreshRSS can poll them.

## Conventions

[CLAUDE.md](CLAUDE.md) carries the agent instructions for this repo. Commits pass a gitleaks pre-commit hook, so run `pre-commit install` once after cloning.
