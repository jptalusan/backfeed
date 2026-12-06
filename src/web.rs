//! axum routes: a small dashboard, the feeds, OPML, the JSON API and health.

use crate::core::{Lane, SourceState};
use crate::feed;
use crate::release::BackfillPolicy;
use crate::store::{Source, Store};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use std::sync::Arc;

#[derive(Clone)]
pub struct App {
    pub store: Store,
    pub base_url: String,
    pub admin_password: Option<String>,
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(dashboard))
        .route("/healthz", get(|| async { "ok" }))
        .route("/opml", get(opml))
        .route("/feeds/{file}", get(feed_xml))
        .route("/api/sources", get(api_sources))
        .route("/api/sources/{id}/{action}", post(api_action))
        .with_state(app)
}

/// Checks HTTP basic auth, which is off until `BACKFEED_ADMIN_PASSWORD` is set.
fn authorized(app: &App, headers: &HeaderMap) -> bool {
    let Some(expected) = &app.admin_password else {
        return true;
    };
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
    else {
        return false;
    };
    // base64 of `user:password`, decoded without pulling in a crate.
    let Some(decoded) = base64_decode(value) else {
        return false;
    };
    decoded
        .split_once(':')
        .map(|(_, pass)| pass == expected)
        .unwrap_or(false)
}

fn base64_decode(input: &str) -> Option<String> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits = 0u32;
    let mut count = 0u32;
    let mut out = Vec::new();
    for c in input.bytes() {
        if c == b'=' {
            break;
        }
        let v = TABLE.iter().position(|t| *t == c)? as u32;
        bits = (bits << 6) | v;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    String::from_utf8(out).ok()
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Basic realm=\"backfeed\"")],
        "authentication required",
    )
        .into_response()
}

// --------------------------------------------------------------------- feeds

async fn feed_xml(
    State(app): State<Arc<App>>,
    Path(file): Path<String>,
    headers: HeaderMap,
) -> Response {
    // axum keeps one parameter per path segment, so the `.xml` comes off here.
    let slug = file.strip_suffix(".xml").unwrap_or(&file);
    let Ok(Some(source)) = app.store.source_by_slug(slug).await else {
        return (StatusCode::NOT_FOUND, "no such feed").into_response();
    };
    let items = match app.store.feed_items(source.id, source.feed_window).await {
        Ok(i) => i,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };

    let etag = feed::etag(&source, &items);
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == etag)
    {
        return StatusCode::NOT_MODIFIED.into_response();
    }
    let last_modified = items.first().map(|i| i.released_at.to_rfc2822());
    let xml = feed::render(&source, &items);

    let mut out = HeaderMap::new();
    out.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/rss+xml; charset=utf-8"),
    );
    if let Ok(v) = header::HeaderValue::from_str(&etag) {
        out.insert(header::ETAG, v);
    }
    if let Some(v) = last_modified.and_then(|lm| header::HeaderValue::from_str(&lm).ok()) {
        out.insert(header::LAST_MODIFIED, v);
    }
    (out, xml).into_response()
}

async fn opml(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    let Ok(sources) = app.store.sources().await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "database error").into_response();
    };
    (
        [(header::CONTENT_TYPE, "text/x-opml; charset=utf-8")],
        feed::opml(&app.base_url, &sources),
    )
        .into_response()
}

// ----------------------------------------------------------------------- api

#[derive(serde::Serialize)]
struct SourceView {
    id: i64,
    slug: String,
    name: String,
    url: String,
    discovery_kind: String,
    state: String,
    feed_url: String,
    counts: std::collections::BTreeMap<String, i64>,
    released: i64,
    total: i64,
    backfill_eta: Option<String>,
    next_poll_at: Option<String>,
    last_error: Option<String>,
}

async fn view_of(app: &App, source: &Source) -> SourceView {
    let counts: std::collections::BTreeMap<String, i64> = app
        .store
        .status_counts(source.id)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();
    let total: i64 = counts.values().sum();
    let released = counts.get("released").copied().unwrap_or(0);
    let queued = app
        .store
        .queued(source.id, Lane::Backfill)
        .await
        .map(|q| q.len())
        .unwrap_or(0);
    let policy = BackfillPolicy {
        cfg: source.backfill.clone(),
    };
    SourceView {
        id: source.id,
        slug: source.slug.clone(),
        name: source.name.clone(),
        url: source.url.to_string(),
        discovery_kind: source.discovery_kind.to_string(),
        state: source.state.as_str().to_string(),
        feed_url: format!(
            "{}/feeds/{}.xml",
            app.base_url.trim_end_matches('/'),
            source.slug
        ),
        released,
        total,
        backfill_eta: policy
            .eta(Utc::now(), queued)
            .map(|d| d.format("%-d %b %Y").to_string()),
        next_poll_at: source.next_poll_at.map(|d| d.to_rfc3339()),
        last_error: source.last_error.clone(),
        counts,
    }
}

async fn api_sources(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    let Ok(sources) = app.store.sources().await else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "database error").into_response();
    };
    let mut out = Vec::new();
    for s in &sources {
        out.push(view_of(&app, s).await);
    }
    Json(out).into_response()
}

async fn api_action(
    State(app): State<Arc<App>>,
    Path((id, action)): Path<(i64, String)>,
    headers: HeaderMap,
) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    let Ok(Some(source)) = app.store.source(id).await else {
        return (StatusCode::NOT_FOUND, "no such source").into_response();
    };
    let host = source.url.host_str().unwrap_or_default().to_string();

    let outcome = match action.as_str() {
        "pause" => app.store.set_state(id, SourceState::Paused).await,
        "resume" => app.store.set_state(id, SourceState::Active).await,
        "recrawl" => {
            app.store
                .enqueue(id, "discover", serde_json::json!({}), &host, Utc::now())
                .await
        }
        "reset" => app.store.reset_source(id).await,
        "release-now" => crate::release::tick(&app.store, Utc::now())
            .await
            .map(|_| ()),
        other => {
            return (StatusCode::BAD_REQUEST, format!("unknown action `{other}`")).into_response()
        }
    };

    match outcome {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

// ----------------------------------------------------------------- dashboard

const STYLE: &str = r#"
:root { color-scheme: light dark; --edge: color-mix(in srgb, currentColor 18%, transparent); }
body { font: 16px/1.5 system-ui, sans-serif; margin: 0 auto; max-width: 48rem; padding: 1.5rem; }
h1 { font-size: 1.3rem; }
.card { border: 1px solid var(--edge); border-radius: 8px; padding: 1rem; margin-bottom: 1rem; }
.card h2 { font-size: 1.05rem; margin: 0 0 .25rem; }
.meta { font-size: .85rem; opacity: .75; }
.badge { font-size: .75rem; border: 1px solid var(--edge); border-radius: 999px; padding: .1rem .5rem; }
.err { color: #c0392b; }
input { width: 100%; font: inherit; padding: .3rem; border: 1px solid var(--edge); border-radius: 4px; background: transparent; color: inherit; }
"#;

async fn dashboard(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    let sources = app.store.sources().await.unwrap_or_default();
    let mut cards = String::new();
    for s in &sources {
        let v = view_of(&app, s).await;
        let eta = v
            .backfill_eta
            .map(|d| format!(" &middot; backfill done {d}"))
            .unwrap_or_default();
        let filtered = v.counts.get("filtered").copied().unwrap_or(0);
        let failed = v.counts.get("failed").copied().unwrap_or(0);
        let error = v
            .last_error
            .map(|e| format!(r#"<p class="meta err">{}</p>"#, html_escape(&e)))
            .unwrap_or_default();
        cards.push_str(&format!(
            r#"<div class="card">
  <h2>{name} <span class="badge">{state}</span> <span class="badge">{kind}</span></h2>
  <p class="meta">{released} of {total} released{eta}</p>
  <p class="meta">{filtered} filtered &middot; {failed} failed</p>
  <input value="{feed}" readonly onclick="this.select()">
  {error}
</div>"#,
            name = html_escape(&v.name),
            state = v.state,
            kind = v.discovery_kind,
            released = v.released,
            total = v.total,
            feed = html_escape(&v.feed_url),
        ));
    }
    if sources.is_empty() {
        cards.push_str(
            r#"<p class="meta">No sources yet. Add one to <code>sources.toml</code> in the data directory and restart.</p>"#,
        );
    }

    let body = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Backfeed</title><style>{STYLE}</style></head>
<body><h1>Backfeed</h1>{cards}
<p class="meta"><a href="/opml">OPML</a> &middot; <a href="/api/sources">API</a></p>
</body></html>"#
    );
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::base64_decode;

    #[test]
    fn decodes_basic_auth_credentials() {
        assert_eq!(
            base64_decode("YWRtaW46aHVudGVyMg==").unwrap(),
            "admin:hunter2"
        );
    }
}
