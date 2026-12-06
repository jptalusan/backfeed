-- Full Phase 1 schema. Columns marked P2 exist now and stay empty until Phase 2.

CREATE TABLE sources (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    slug                 TEXT    NOT NULL UNIQUE,
    name                 TEXT    NOT NULL,
    url                  TEXT    NOT NULL,
    discovery_kind       TEXT    NOT NULL,
    discovery_cfg        TEXT    NOT NULL DEFAULT '{}',
    selectors            TEXT    NOT NULL DEFAULT '{}',
    filter_cfg           TEXT    NOT NULL DEFAULT '{}',
    backfill_cfg         TEXT    NOT NULL DEFAULT '{}',
    fresh_cfg            TEXT    NOT NULL DEFAULT '{}',
    timezone             TEXT    NOT NULL DEFAULT 'America/Chicago',
    feed_window          INTEGER NOT NULL DEFAULT 30,
    cutoff_at            TEXT    NOT NULL,
    poll_interval_min    INTEGER NOT NULL DEFAULT 360,  -- P2 default 15 for feeds
    next_poll_at         TEXT,
    state                TEXT    NOT NULL DEFAULT 'draft',
    guid_epoch           INTEGER NOT NULL DEFAULT 1,
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    last_error           TEXT,
    created_at           TEXT    NOT NULL,
    updated_at           TEXT    NOT NULL
);

CREATE TABLE articles (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    source_id        INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    url              TEXT    NOT NULL,
    url_norm         TEXT    NOT NULL,
    external_id      TEXT,                      -- P2
    title            TEXT,
    author           TEXT,
    series           TEXT,
    published_at     TEXT,
    discovered_order INTEGER NOT NULL DEFAULT 0,
    lane             TEXT    NOT NULL,
    status           TEXT    NOT NULL,
    filter_reason    TEXT,
    content_html     TEXT,
    summary          TEXT,
    image_url        TEXT,
    word_count       INTEGER NOT NULL DEFAULT 0,
    content_hash     TEXT,
    hints            TEXT    NOT NULL DEFAULT '{}',  -- P2
    fetched_at       TEXT,
    error            TEXT,
    created_at       TEXT    NOT NULL
);

CREATE UNIQUE INDEX articles_source_urlnorm ON articles(source_id, url_norm);
CREATE UNIQUE INDEX articles_source_extid   ON articles(source_id, external_id) WHERE external_id IS NOT NULL;
CREATE INDEX articles_pick ON articles(source_id, lane, status, published_at);

CREATE TABLE releases (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    source_id   INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    article_id  INTEGER NOT NULL REFERENCES articles(id) ON DELETE CASCADE,
    lane        TEXT    NOT NULL,
    guid_epoch  INTEGER NOT NULL,
    released_at TEXT    NOT NULL
);

CREATE INDEX releases_feed ON releases(source_id, released_at DESC);

CREATE TABLE jobs (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    source_id  INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    kind       TEXT    NOT NULL,
    payload    TEXT    NOT NULL DEFAULT '{}',
    host       TEXT    NOT NULL,
    attempts   INTEGER NOT NULL DEFAULT 0,
    run_after  TEXT    NOT NULL,
    status     TEXT    NOT NULL DEFAULT 'queued',
    last_error TEXT
);

CREATE INDEX jobs_runnable ON jobs(status, run_after);
CREATE INDEX jobs_host ON jobs(host);

CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
