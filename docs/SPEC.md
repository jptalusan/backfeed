# Backfeed: Archive-to-RSS Replay Service (System Spec)

Dec 6, 2026 · @JP

## Summary and phases

Backfeed is a self-hosted Rust service that turns websites into full-text RSS feeds for FreshRSS. **Phase 1 builds archive replay only.** Phase 2 adds link feeds (a self-hosted replacement for morss on Hacker News). Phase 1 must ship the traits, settings, and database columns that Phase 2 plugs into, so Phase 2 adds code without changing the schema or rewriting the pipeline.

|  | Phase 1: archive replay | Phase 2: link feeds |
| --- | --- | --- |
| Example | MTG story archive on magic.wizards.com | news.ycombinator.com, any RSS/Atom feed |
| Input | A site section URL | A feed or API |
| Items come from | Sitemap or listing-page crawl | Polling the feed or HN API |
| Articles live on | One site | Many sites |
| Default release | Backfill from the oldest at 1 per day; new articles right away | No backfill; new articles right away |

Both phases share fetching, extraction, content filtering, storage, the feed writer, and the UI. A source only differs in its **discoverer** (where items come from) and its **release lanes** (how old and new items reach the feed).

Every feed carries the full article text and nothing else: no comments, no discussion threads, no points or comment counts.

## Goals and non-goals

**Goals**

- One RSS feed per source, with the whole article body in each item, readable in FreshRSS without opening the site.
- Older articles released at a set pace starting from the earliest; new articles released as soon as they appear.
- Text articles only: video, audio, and media-first links filtered out automatically.
- Fast and light: one static binary, under 50 MB RAM at idle, Docker image under 30 MB.
- A small web UI to add sources, preview results, change settings, and copy feed URLs.
- Phase 2 can be added without a schema rewrite or breaking changes to Phase 1 code.

**Non-goals**

- Public hosting. Feeds hold full copies of other sites' articles and are for personal LAN use only.
- Comments, discussion threads, or social metadata of any kind.
- Multi-user accounts, or a built-in reader (FreshRSS is the reader).
- A general-purpose crawler. Each source is one section of one site, or one feed.
- JavaScript rendering in Phase 1 (an optional headless sidecar is a later add-on).

## Architecture

Backfeed is one Rust binary: an HTTP server, background workers, and an embedded SQLite database in one process. Nothing else has to run alongside it.

&#91;embedded content: Backfeed architecture · 3 tasks, 1 database\]

The crawler fills SQLite in the background, the release task moves articles into feeds on schedule, and FreshRSS only ever talks to the web server. In Phase 2 a poller task joins the crawler, writing to the same tables.

| Concern | Choice | Notes |
| --- | --- | --- |
| Language / runtime | Rust (stable), Tokio | One async runtime for server and workers |
| HTTP server | axum | UI, feeds, JSON API |
| UI | askama templates + htmx, CSS embedded | Server-rendered, no Node build step |
| Database | SQLite via sqlx, WAL mode | One file at `/data/backfeed.db` |
| HTTP client | reqwest (rustls), gzip/brotli | One shared client, per-host limiter in front |
| HTML parsing | scraper | Listing pages and selector overrides |
| Main-content extraction | a Readability port (e.g. `dom_smoothie` or `readability`) | Used when no content selector is set |
| Sanitizing | ammonia | Strips scripts, iframes, trackers, event handlers |
| Sitemaps / feeds | quick-xml; `feed-rs` (Phase 2) | Sitemap indexes; RSS/Atom/JSON Feed input |
| Feed output | `rss` crate | RSS 2.0 with `content:encoded` |
| Scheduling | tokio intervals + `cron` crate | Per-source schedules in the source's timezone |
| Logging | tracing | Plain stdout, readable in Dockge |

**Crate layout** (one Cargo workspace, so Phase 2 code lands in its own modules)

- `core`: domain types, traits (see Extension points), settings structs.
- `store`: sqlx queries and migrations.
- `fetch`: HTTP client, per-host rate limiter, robots.txt cache.
- `extract`: extraction pipeline and content filters.
- `discover`: `SitemapDiscoverer`, `ListingDiscoverer` (Phase 1); `FeedDiscoverer`, `HnDiscoverer` (Phase 2).
- `release`: lane scheduler and release policies.
- `feed`: RSS and OPML writers.
- `web`: axum routes, templates, JSON API.
- `app`: the binary that wires them together and starts the tasks.

**Tasks in the process**

- **Web:** serves the UI, `/feeds/*`, `/opml`, `/api/*`, `/healthz`.
- **Job runner:** takes jobs from the `jobs` table (discover, fetch, poll). Up to 4 run at once, one at a time per host.
- **Release ticker:** wakes every minute, finds sources that are due, and writes releases.
- Feeds are built from the `releases` table when requested and cached in memory until the next release for that source.

## Extension points

The pipeline is built around four traits. Phase 1 has implementations for archives, and Phase 2 adds new implementations without changing the job runner, release ticker, or feed writer.

```rust
/// Finds candidate items for a source.
#[async_trait]
pub trait Discoverer: Send + Sync {
    fn kind(&self) -> DiscoveryKind; // Sitemap | Listing | Feed | HackerNews | Wayback
    /// Called once for a backfill crawl, then on every poll for fresh items.
    async fn discover(&self, ctx: &SourceCtx, since: Option<DateTime<Utc>>)
        -> Result<Vec<Candidate>>;
}

/// A discovered item before its page is fetched.
pub struct Candidate {
    pub url: Url,
    pub external_id: Option<String>, // e.g. HN item id; used for dedupe and guid
    pub title: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub hints: CandidateHints,       // title tags, score (selection only), self-post text
}

/// Turns a fetched page into a clean article.
pub trait Extractor: Send + Sync {
    fn extract(&self, page: &FetchedPage, sel: &SelectorOverrides) -> Result<Extracted>;
}

/// Runs before fetch (on the Candidate) and after extraction. First Drop wins.
pub trait ContentFilter: Send + Sync {
    fn pre_fetch(&self, c: &Candidate, cfg: &FilterCfg) -> Verdict;
    fn post_fetch(&self, c: &Candidate, page: &FetchedPage, x: &Extracted, cfg: &FilterCfg) -> Verdict;
}
pub enum Verdict { Keep, Drop(String), LinkOnly(String) } // LinkOnly = publish without a body (PDFs)

/// Decides which queued articles to release at a tick.
pub trait ReleasePolicy: Send + Sync {
    fn due(&self, now: DateTime<Utc>, state: &LaneState) -> bool;
    fn pick(&self, queue: &[QueuedArticle], state: &LaneState) -> Vec<ArticleId>;
}
```

**Rules that keep Phase 2 a plug-in**

- Sources store `discovery_kind` plus a JSON `discovery_cfg`. The job runner looks up the `Discoverer` in a registry by kind, so a new kind is one new struct and one registry line.
- Settings structs use `#[serde(default)]` everywhere, so new fields never break saved sources.
- `articles.external_id`, `articles.hints` (JSON), and `sources.poll_interval_min` exist from the first migration, even though Phase 1 leaves them empty.
- Release lanes (backfill and fresh) are in Phase 1, because archives that keep publishing need both. Phase 2 uses the same lanes with different defaults.
- The UI renders settings forms from the source's discovery kind, so Phase 2 adds a form partial, not a new page.

## Sources, lanes and lifecycle

A source is one URL plus its settings, and it produces exactly one feed. Its articles reach the feed through two lanes that run side by side, so old articles trickle in while new ones arrive right away.

**Concepts**

- **Source:** URL, name, slug, discovery kind and config, filter settings, lane settings, state.
- **Article:** one discovered page: URL, title, original publish date, extracted HTML, status (`discovered`, `fetched`, `filtered`, `link_only`, `failed`, `skipped`, `released`).
- **Cutoff:** the time the source was added. Articles published before it belong to the backfill lane, and articles published after it belong to the fresh lane. Articles with no date go to the backfill lane.
- **Backfill lane:** older articles, released at a steady pace (default 1 per day, oldest first).
- **Fresh lane:** new articles, released on the next check (default) or as a daily digest.
- **Release:** an append-only record that article X entered the feed at time T. The feed is built from releases.

**States**

1. **Draft:** the URL is entered, and the wizard runs a preview: the strategy found, the first 10 articles with dates, and one extracted article rendered.
2. **Discovering:** the backfill crawl collects article URLs within the caps (max pages, max articles, optional time budget).
3. **Active:** articles are fetched and extracted oldest first, both lanes release on schedule, and the source is re-checked for new articles every `poll_interval_min` (default 360 for archives).
4. **Backfill done:** the backfill lane is empty and only the fresh lane runs. The source stays Active.
5. **Paused:** nothing is fetched or released until resumed. A source pauses itself after 10 failures in a row.

The user can pause, resume, re-crawl, or reset a source at any time. Reset clears its releases and starts both lanes again with a new guid epoch, so FreshRSS treats the replayed items as new.

## Discovery strategies

In `auto` mode Backfeed picks a strategy from the URL, and the user can override it with explicit settings. Every override can be tested with the preview button before saving.

| Kind | Phase | How it finds items | Used for |
| --- | --- | --- | --- |
| `sitemap` | 1 | Reads `robots.txt` and `/sitemap.xml` (plus indexes), and keeps URLs under the source's path prefix. `<lastmod>` is a fallback date. | Backfill; re-check for new articles |
| `listing` | 1 | Starts at the URL, collects links with `link_selector`, and follows `next_selector` or a `?page={n}` pattern until no new links appear or `max_pages` is hit. | Backfill; re-check reads page 1 only |
| `wayback` | 1 (optional, off) | Internet Archive CDX API for URLs under the prefix. | Articles removed or moved in a redesign |
| `feed` | 2 | Polls an RSS/Atom/JSON Feed. | Fresh lane; also re-check for archives that advertise a feed |
| `hackernews` | 2 | Polls the HN Firebase API (`topstories`, `beststories`, `showstories`). | Fresh lane |

**Auto order for a site URL:** sitemap, then listing. If the page advertises an RSS feed, it is used for re-checks once Phase 2 ships; until then, re-checks reuse the backfill strategy.

**Dedupe:** URLs are normalized (lowercase host, strip `utm_*` and other tracking parameters, fragments, and trailing slashes) and unique per source. `external_id` is unique per source when present.

**Caps per source:** `max_pages` (500), `max_articles` (5,000), and `crawl_budget_min` (optional). The preview shows when a cap was hit.

## Extraction and content filtering

Each item is checked by the pre-fetch filters, fetched, extracted, then checked by the post-fetch filters. Only text articles reach a feed. Dropped items are kept with a reason so the user can review them.

**Extraction**

- **Title:** `title_selector`, else `og:title`, `<h1>`, `<title>`.
- **Date:** `date_selector`, else `article:published_time`, JSON-LD `datePublished`, `<time datetime>`, sitemap `lastmod`. Undated articles are placed by discovery order and flagged.
- **Body:** `content_selector`, else Readability. Elements matching `remove_selectors` are stripped. Defaults always include comment areas (`#comments`, `.comments`, Disqus, Commento, Giscus, and similar embeds), share bars, and newsletter boxes.
- **Clean-up:** absolute links and image URLs, `srcset` and `data-src` resolved to plain `src`, sanitized with ammonia, images hot-linked (not downloaded).
- **Series (optional):** `series_selector` or a URL regex captures a storyline or set name for the item header and for series ordering.
- **No comments, ever:** Backfeed never fetches comment APIs or discussion pages for any source.

**Content filters, cheapest first** (first match decides)

1. **Title tags:** titles ending in `[video]` or `[audio]`, plus user title patterns.
2. **Blocked domains:** youtube.com, youtu.be, vimeo.com, twitch.tv, tiktok.com, dailymotion.com, open.spotify.com, podcasts.apple.com, soundcloud.com. The list is global and editable, with per-source additions and an allow list that overrides it.
3. **URL extension:** `.mp4`, `.webm`, `.mov`, `.mp3`, `.m4a`.
4. **Content-Type:** `video/*` or `audio/*` in the response headers drops the item before the body is read.
5. **After extraction:** drop if the page declares itself a video (`og:type` = `video.*`, or a JSON-LD `VideoObject` as the main entity), or if the text is under `min_words` (default 250) and the page embeds a video or audio player.

**PDFs** have their own toggle, `pdf_mode` (global, with a per-source override). PDFs are recognized by a `[pdf]` title tag, a `.pdf` URL, or an `application/pdf` Content-Type, and are never downloaded.

| `pdf_mode` | Behavior |
| --- | --- |
| `link` (default) | Publish the item with a "PDF" badge, the source domain, and a link that opens the PDF. Status `link_only`. |
| `block` | Drop it as filtered, reason "pdf". |

**Filtered items** stay in the database with `status = filtered` and a `filter_reason` (for example "domain: youtube.com" or "212 words + video embed"). The source page lists them, with **Release anyway** and **Always allow this domain** buttons.

**Extraction failures:** under 200 characters of text, or a page that needs JavaScript, marks the article `failed` with a reason. Archive sources skip it. Phase 2 link feeds publish it with `og:description` and the link instead.

## Release scheduling

Each source has two release lanes with their own settings. By default the backfill lane releases 1 article per day at 07:00 America/Chicago, oldest first, and the fresh lane releases new articles at the next check.

**Backfill lane** (articles published before the cutoff)

| Setting | Values | Default (site URL) | Default (feed URL, Phase 2) |
| --- | --- | --- | --- |
| `backfill` | `none` · `recent` · `full` | `full` | `none` |
| `backfill_recent` | last N items or last N days | 20 items | n/a |
| `items_per_release` | 1 to 20 | 1 | n/a |
| `schedule` | daily at HH:MM · weekdays at HH:MM · every N hours · cron | daily 07:00 | n/a |
| `order` | oldest first · newest first · random · series then date | oldest first | n/a |
| `start_from` | first article · a chosen article · a date | first article | n/a |
| `finish_by` | optional date; sets the rate needed to finish by then | none | n/a |

**Fresh lane** (articles published after the cutoff)

| Setting | Values | Default |
| --- | --- | --- |
| `new_items` | `immediate` · `digest` · `append` (queue behind backfill) · `ignore` | `immediate` |
| `digest_time`, `digest_size` | HH:MM, top N | 07:00, 10 |
| `poll_interval_min` | minutes between checks for new articles | 360 (archive), 15 (feed) |

**Shared settings:** `timezone` (default `America/Chicago`), `feed_window` (items kept in the feed XML, default 30), `catch_up` (default off).

**Rules**

- Each lane is a `ReleasePolicy`. The ticker checks both lanes every minute and writes releases in one transaction.
- If a backfill tick comes before enough articles are fetched, release what is ready and log a warning. Never release a `failed` or `filtered` article.
- If the server was down at a tick, release one batch when it comes back, not every missed batch (unless `catch_up` is on).
- **Release now** sends the next backfill batch right away and does not move the schedule.
- Changing `order` or `start_from` only affects unreleased articles.
- **Backfill ETA** on the source page: "580 articles at 1/day: done 9 Jul 2028". With `finish_by`, the rate is computed and shown instead.

## Feed output

Each source is served as RSS 2.0 at `/feeds/{slug}.xml`. The full article HTML goes in `content:encoded`, so FreshRSS shows the whole article inline.

| RSS field | Value |
| --- | --- |
| channel `<title>` / `<link>` | Source name / source URL |
| item `<title>` | Article title, with an optional `[Series]` prefix |
| item `<link>` | Original article URL |
| `<guid isPermaLink="false">` | `backfeed:{source_id}:e{epoch}:{article_id}`, or `...:hn{id}` when `external_id` is set. Never reused. |
| `<pubDate>` | **Release time**, not the original date, so readers sort it as new |
| `<description>` | First 300 characters of plain text |
| `<content:encoded>` | A one-line header (site domain · "Originally published 14 Mar 2019" · series), the sanitized article HTML, then a "Read on {domain}" link. Link-only items (PDFs) carry the header, a "PDF" badge, and the link. |
| `<category>` | Series name, when captured |
| `<enclosure>` | Lead image, when found |

No item ever includes comments, comment counts, points, or discussion links.

**Other endpoints**

- `/opml`: all feeds as OPML, for a one-step import into FreshRSS.
- `/feeds/all.xml`: every source combined (optional, off by default).
- `ETag` and `Last-Modified` on every feed, with 304 when nothing changed.
- Optional per-feed token (`?key=...`) for setups where the port is reachable outside the LAN.

## Web UI

The UI has four server-rendered pages that use htmx for in-place updates. There is no JavaScript framework, it works in a phone browser, and it follows the system light/dark theme.

1. **Dashboard:** one card per source with name, discovery kind, state badge, progress ("142 of 580 released"), backfill ETA, next release time, filtered count, last error, a **Copy feed URL** button, and Pause/Resume.
2. **Add source wizard**
   1. Paste a URL and name it (the slug is generated).
   2. Preview: the detected strategy, the first 10 articles with dates, and one extracted article rendered as it will look in FreshRSS.
   3. **Advanced** panel: selector overrides (link, next page, title, date, content, remove, series) and filter settings. Each change re-runs the preview.
   4. Lane settings with URL-based defaults, then save. Discovery starts right away.
3. **Source detail:** settings form, crawl log, and tabs for **Queue**, **Released**, **Filtered**, and **Failed**. Row actions: skip, release now, re-fetch, move to front, release anyway, always allow domain.
4. **Settings:** global defaults (timezone, rate limit, user agent, feed window, `pdf_mode`), the domain blocklist, OPML export, and a database backup download.

Settings forms are chosen by discovery kind, so Phase 2 adds form partials for `feed` and `hackernews` without new pages.

**Auth:** none by default (LAN only). Setting `BACKFEED_ADMIN_PASSWORD` turns on HTTP basic auth for the UI and `/api`. Feeds stay open (or use the per-feed token) so FreshRSS can poll them without extra setup.

## Data model

Five SQLite tables, created by migrations embedded in the binary (`sqlx::migrate!`) and run on startup. Columns marked (P2) are created in Phase 1 and left empty until Phase 2.

| Table | Columns |
| --- | --- |
| `sources` | id, slug (unique), name, url, discovery\_kind, discovery\_cfg (JSON), selectors (JSON), filter\_cfg (JSON), backfill\_cfg (JSON), fresh\_cfg (JSON), timezone, feed\_window, cutoff\_at, poll\_interval\_min, next\_poll\_at, state, guid\_epoch, consecutive\_failures, last\_error, created\_at, updated\_at |
| `articles` | id, source\_id, url, url\_norm, external\_id (P2), title, author, series, published\_at, discovered\_order, lane (`backfill`/`fresh`), status, filter\_reason, content\_html, summary, image\_url, word\_count, content\_hash, hints (JSON, P2), fetched\_at, error, created\_at |
| `releases` | id, source\_id, article\_id, lane, guid\_epoch, released\_at |
| `jobs` | id, source\_id, kind (`discover`/`fetch`/`poll`), payload (JSON), host, attempts, run\_after, status, last\_error |
| `settings` | key, value (JSON): global defaults and the domain blocklist |

**Constraints and indexes**

- `UNIQUE(source_id, url_norm)` and `UNIQUE(source_id, external_id)` on `articles`.
- `articles(source_id, lane, status, published_at)` for picking the next release.
- `releases(source_id, released_at DESC)` for building feeds.
- `jobs(status, run_after)` and `jobs(host)` for the runner and the per-host limiter.

JSON columns are deserialized into settings structs with `#[serde(default)]`, so new options never need a migration.

## HTTP API

The UI calls the same JSON API, so a different front end could replace it later. All `/api` routes sit behind basic auth when it is turned on.

| Method + path | Purpose |
| --- | --- |
| `GET /api/sources` | List sources with progress, ETA, and counts per status |
| `POST /api/sources` | Create a source (url, name, any settings) |
| `POST /api/preview` | Dry run: detect the strategy, return 10 candidates and 1 extracted article. Saves nothing |
| `GET` / `PATCH` / `DELETE /api/sources/{id}` | Read, update, or remove a source |
| `POST /api/sources/{id}/{action}` | `pause`, `resume`, `recrawl`, `release-now`, `reset` |
| `GET /api/sources/{id}/articles?status=&lane=&page=` | Paged article list |
| `POST /api/articles/{id}/{action}` | `skip`, `refetch`, `release-now`, `move-to-front`, `release-anyway` |
| `GET` / `PUT /api/settings` | Global defaults and domain blocklist |
| `POST /api/settings/allow-domain` | Add a domain to the allow list |
| `GET /api/backup` | Download a consistent SQLite backup |
| `GET /feeds/{slug}.xml`, `GET /opml`, `GET /healthz` | Feeds, OPML, liveness |

## Crawling politeness and error handling

Crawls are slow on purpose: at most one request every 3 seconds per host by default, so a 600-article archive takes about 30 minutes. Different hosts are fetched in parallel (up to 4), which matters for Phase 2 link feeds.

**Politeness**

- A per-host token bucket, 3 s by default, set globally or per source.
- `robots.txt` is respected by default (cached for 24 h). A per-source override exists, and the UI warns when it is used.
- Honest user agent: `Backfeed/0.1 (+personal RSS archive reader)`.
- Conditional GETs (`If-None-Match`, `If-Modified-Since`) on re-checks and polls.

**Errors and retries**

- Network errors, 429, and 5xx retry with backoff (1 min, 5 min, 30 min, 2 h), up to 4 attempts. A 429 `Retry-After` is honored.
- 404 and 410 mark the article `failed` with no retry.
- 10 failures in a row pause the source and show a red badge with the last error.
- Duplicate bodies are caught by `content_hash`.
- All jobs are stored in SQLite, so a restart resumes where it left off.

## Deployment on TrueNAS Dockge with FreshRSS

Backfeed ships as one Docker image and runs as its own Dockge stack. It joins FreshRSS's Docker network, so FreshRSS polls it by container name and the feeds never leave the LAN.

**Image**

- Multi-stage Dockerfile: `rust:slim` builder with `cargo build --release --target x86_64-unknown-linux-musl`, then `gcr.io/distroless/static` with CA certificates.
- Runs as a non-root UID. `/data` is the only writable path.
- `HEALTHCHECK` calls `/healthz`.

**Build and publish (GitHub Actions to GHCR)**

The image is built by GitHub Actions on every push to `main` and every `v*` tag, and published to GitHub Container Registry as a **public** package at `ghcr.io/<github-user>/backfeed`. Public images on GHCR are free, the workflow logs in with the built-in `GITHUB_TOKEN` (no extra secrets), and Dockge can pull without logging in. The image holds no secrets, so it is safe to make public even if the repo is private.

File `.github/workflows/docker.yml`:

```yaml
name: docker
on:
  push:
    branches: [main]
    tags: ['v*']
  workflow_dispatch:
permissions:
  contents: read
  packages: write
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: docker/setup-buildx-action@v3
      - uses: docker/login-action@v3
        with:
          registry: ghcr.io
          username: ${{ github.actor }}
          password: ${{ secrets.GITHUB_TOKEN }}
      - id: meta
        uses: docker/metadata-action@v5
        with:
          images: ghcr.io/${{ github.repository_owner }}/backfeed
          tags: |
            type=raw,value=latest,enable={{is_default_branch}}
            type=semver,pattern={{version}}
            type=sha,format=short
      - uses: docker/build-push-action@v6
        with:
          context: .
          platforms: linux/amd64
          push: true
          tags: ${{ steps.meta.outputs.tags }}
          labels: ${{ steps.meta.outputs.labels }}
          cache-from: type=gha
          cache-to: type=gha,mode=max
```

**One-time setup:** after the first run, open the package on GitHub (Your profile, Packages, backfeed, Package settings) and set visibility to Public.

**Tags:** `latest` follows `main`; `0.1.0` comes from a `v0.1.0` git tag; `sha-abc1234` from every build. Use `latest` while developing, and pin a version once it is stable.

**Updating on Dockge:** push to `main` (or tag a release), wait for the workflow to finish (about 5 minutes with the build cache), then click **Update** on the backfeed stack in Dockge to pull the new image and restart. `/data` is a volume, so sources and releases survive updates, and migrations run on startup.

**Docker Hub instead:** also free for public images. Change `registry` to `docker.io`, use a Docker Hub access token stored as repo secrets `DOCKERHUB_USERNAME` / `DOCKERHUB_TOKEN`, and set `images` to `<dockerhub-user>/backfeed`. GHCR is the default here because it needs no extra account or secrets.

**Compose file for Dockge**

```yaml
services:
  backfeed:
    image: ghcr.io/<github-user>/backfeed:latest
    container_name: backfeed
    restart: unless-stopped
    ports:
      - "8095:8080"          # UI from the LAN
    volumes:
      - /mnt/<pool>/apps/backfeed:/data
    environment:
      - TZ=America/Chicago
      - BACKFEED_BASE_URL=http://backfeed:8080
      - BACKFEED_ADMIN_PASSWORD=        # optional
      - RUST_LOG=info
    networks: [freshrss_net]
networks:
  freshrss_net:
    external: true           # the network the FreshRSS stack already uses
```

**Environment variables**

| Variable | Default | Purpose |
| --- | --- | --- |
| `BACKFEED_BIND` | `0.0.0.0:8080` | Listen address |
| `BACKFEED_DATA_DIR` | `/data` | SQLite file and backups |
| `BACKFEED_BASE_URL` | none | Base for feed URLs shown in the UI and in OPML |
| `BACKFEED_ADMIN_PASSWORD` | none | Turns on basic auth for the UI and API |
| `BACKFEED_RATE_LIMIT_MS` | `3000` | Default per-host request interval |
| `BACKFEED_MAX_PARALLEL_HOSTS` | `4` | Hosts fetched at once |
| `BACKFEED_USER_AGENT` | see Politeness | Override the user agent |
| `TZ` | `UTC` | Default schedule timezone |

**Hooking up FreshRSS:** add `http://backfeed:8080/feeds/<slug>.xml` as a normal feed, or import `/opml`. Set each feed's refresh interval to 1 hour or less (15 minutes for Phase 2 news feeds).

## Phase 2: link feeds (Hacker News, morss replacement)

Phase 2 adds two discoverers, `feed` and `hackernews`, on top of the Phase 1 pipeline. It replaces `morss.it` for Hacker News: each new story's linked article is fetched, extracted, filtered, and published in full, with no comments or discussion data.

**What Phase 2 adds**

- `FeedDiscoverer`: polls RSS/Atom/JSON Feed (via `feed-rs`) every `poll_interval_min` (default 15). Uses each item's link as the candidate URL and its guid as `external_id`.
- `HnDiscoverer`: polls the HN Firebase API list chosen in settings (`topstories` default, `beststories`, or `showstories`), then fetches each item.
- Form partials for both in the wizard and Source detail.
- Fallback for failed extraction: publish with `og:description`, the lead image, and the link, flagged in the UI (archives skip these instead).

**Hacker News settings**

| Setting | Default | Notes |
| --- | --- | --- |
| `hn_list` | `topstories` | Which API list to poll |
| `min_points` | 100 | Used only to choose stories; never shown |
| `score_wait_hours` | 24 | Hold a story until it reaches `min_points`; drop it after this |
| `include_show_hn` | on | Only when it links to an external page |
| `title_include` / `title_exclude` | empty | Keyword patterns |
| Story types skipped | Ask HN, polls, job threads | These are discussions, not articles |

**Defaults for link feeds:** backfill `none`, fresh lane `immediate`, so adding HN never floods FreshRSS with old stories. `digest` (top 10 at 07:00) is an option.

**Dedupe:** guid `backfeed:{source_id}:hn{id}`, so a story that leaves and returns to the front page appears once.

**Content filters apply unchanged:** YouTube and other video links, `[video]` and `[audio]` titles, and media pages are dropped; PDFs follow `pdf_mode`.

## Milestones and acceptance criteria

Phase 1 has three milestones and Phase 2 has one. Each milestone ends with a working feed in FreshRSS, so the coding agent can stop and test after each.

**M1: Core pipeline, no UI (Phase 1)**

- [ ] Workspace and crates as in Architecture, all four traits, the registry, and the full schema including (P2) columns.
- [ ] Sitemap and listing discoverers, extraction, content filters, `pdf_mode`.
- [ ] Both release lanes, the ticker, and `/feeds/{slug}.xml`. Sources come from a seed TOML file.
- [ ] Accept: the MTG story archive produces a feed whose first item is the oldest story found, with full text in FreshRSS and no comment areas.
- [ ] Dockerfile and the GitHub Actions workflow publishing to GHCR; the stack runs on Dockge from the published image.

**M2: Web UI and API (Phase 1)**

- [ ] Dashboard, Add source wizard with live preview, Source detail with all tabs, Settings.
- [ ] JSON API, OPML, optional basic auth.
- [ ] Accept: a new archive source can be added from a phone browser in under 2 minutes with no file edits.

**M3: Hardening (Phase 1)**

- [ ] Retries, auto-pause, ETag/304, reset with guid epoch, backup download, backfill ETA and `finish_by`.
- [ ] Optional Wayback discoverer.
- [ ] Accept: idle memory under 50 MB, image under 30 MB, a restart in the middle of a crawl loses no progress, and a new MTG story appears in the fresh lane within one poll while the backfill keeps its pace.

**M4: Link feeds (Phase 2)**

- [ ] `FeedDiscoverer`, `HnDiscoverer`, their form partials, the extraction fallback.
- [ ] Accept: adding `news.ycombinator.com` needs no schema migration and no changes to the release, feed, or job code; FreshRSS shows full-text HN stories above 100 points within 15 minutes, with no YouTube links and no comments.

**Testing:** unit tests for URL normalization, date parsing, filters, and both lanes with a mocked clock. Integration tests run against saved HTML and API fixtures, never live sites.

## Open questions

- Is the MTG story archive server-rendered HTML? Check with the M1 preview before planning a headless sidecar.
- Should images be downloaded and served locally, so old articles keep their images if the site removes them? It costs disk space, so it would be a per-source toggle.
- Is the combined `all.xml` feed wanted, or only per-source feeds?
- Should a finished backfill be able to loop back to the start?
