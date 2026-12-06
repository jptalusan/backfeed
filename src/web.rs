//! axum routes: a small dashboard, the feeds, OPML, the JSON API and health.

use crate::core::{DiscoveryKind, Lane, SourceState};
use crate::discover::Registry;
use crate::feed;
use crate::fetch::Fetcher;
use crate::forms::SourceForm;
use crate::preview::{self, Preview, PreviewRequest};
use crate::release::BackfillPolicy;
use crate::store::{Source, SourceSpec, Store};
use axum::extract::{Form, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use std::sync::Arc;

#[derive(Clone)]
pub struct App {
    pub store: Store,
    pub base_url: String,
    pub admin_password: Option<String>,
    pub fetcher: Fetcher,
    pub registry: Arc<Registry>,
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(dashboard))
        .route("/add", get(add_page))
        .route("/healthz", get(|| async { "ok" }))
        .route("/opml", get(opml))
        .route("/feeds/{file}", get(feed_xml))
        .route("/static/htmx.min.js", get(htmx_js))
        // The form posts here and gets HTML back, so htmx can swap it in.
        .route("/ui/preview", post(ui_preview))
        .route("/ui/sources", post(ui_create))
        .route("/ui/sources/{id}/{action}", post(ui_action))
        .route("/api/preview", post(api_preview))
        .route("/api/sources", get(api_sources).post(api_create))
        .route(
            "/api/sources/{id}",
            get(api_get).patch(api_patch).delete(api_delete),
        )
        .route("/api/sources/{id}/{action}", post(api_action))
        .with_state(app)
}

/// htmx is vendored rather than loaded from a CDN, so the UI works on a LAN
/// with no internet and never calls out to a third party.
async fn htmx_js() -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            ),
            (header::CACHE_CONTROL, "public, max-age=604800"),
        ],
        include_str!("../static/htmx.min.js"),
    )
        .into_response()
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

/// True when a state-changing form post came from this server's own pages.
/// A browser sends `Origin` on cross-site posts and attaches cached basic-auth
/// credentials, so without this a drive-by page could reset a source.
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && *v != "null")
    else {
        // curl and the seed path send no Origin, and neither does a same-origin
        // GET turned into a post by a plain HTML form in older browsers.
        return true;
    };
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    origin
        .split_once("://")
        .map(|(_, rest)| rest == host)
        .unwrap_or(false)
}

fn forbidden_origin() -> Response {
    (StatusCode::FORBIDDEN, "this request came from another site").into_response()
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

/// Checks what the JSON paths would otherwise write straight through. The form
/// path already cleans these in `SourceForm::to_spec`, so this closes the gap
/// for `POST /api/sources` and `PATCH /api/sources/{id}`.
fn validate_spec(spec: &mut SourceSpec, taken: &[String]) -> Result<(), String> {
    anyhow_url(&spec.url)?;

    spec.name = spec.name.trim().to_string();
    if spec.name.is_empty() {
        return Err("a name is required".into());
    }

    // A slug is in the feed URL, so it is cleaned and never left empty.
    let cleaned = crate::slug::slugify(&spec.slug);
    spec.slug = if cleaned.is_empty() {
        crate::slug::generate(&spec.name, taken)
    } else {
        cleaned
    };

    if let Some(tz) = &spec.timezone {
        if !tz.trim().is_empty() && tz.parse::<chrono_tz::Tz>().is_err() {
            return Err(format!(
                "`{tz}` is not a timezone name like America/Chicago"
            ));
        }
    }
    Ok(())
}

/// A source URL is http or https. Anything else cannot be crawled.
fn anyhow_url(raw: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(raw.trim()).map_err(|e| format!("`{raw}` is not a URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "a source URL is http or https, not `{}`",
            url.scheme()
        ));
    }
    Ok(url)
}

/// Resolves a source's discovery kind, detecting it when the caller said `auto`.
async fn kind_for(app: &App, spec: &SourceSpec) -> Result<DiscoveryKind, String> {
    match &spec.discovery_kind {
        Some(k) if !k.is_empty() && k != "auto" => {
            DiscoveryKind::parse(k).map_err(|e| e.to_string())
        }
        _ => {
            let url = anyhow_url(&spec.url)?;
            Ok(crate::discover::detect(&app.fetcher, &url).await)
        }
    }
}

/// Creates the source and queues its first crawl.
async fn create_source(app: &App, spec: &SourceSpec) -> Result<i64, String> {
    let url = anyhow_url(&spec.url)?;
    if app
        .store
        .source_by_slug(&spec.slug)
        .await
        .map_err(|e| e.to_string())?
        .is_some()
    {
        return Err(format!(
            "the slug `{}` is taken, and a slug is in the feed URL",
            spec.slug
        ));
    }
    let kind = kind_for(app, spec).await?;
    let id = app
        .store
        .upsert_source(spec, kind)
        .await
        .map_err(|e| e.to_string())?;
    app.store
        .enqueue(
            id,
            "discover",
            serde_json::json!({}),
            url.host_str().unwrap_or_default(),
            Utc::now(),
        )
        .await
        .map_err(|e| e.to_string())?;
    tracing::info!(slug = %spec.slug, kind = %kind, "source added, queuing discovery");
    Ok(id)
}

async fn api_preview(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(req): Json<PreviewRequest>,
) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    match preview::run(&app.fetcher, &app.registry, &req).await {
        Ok(p) => Json(p).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_create(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(mut spec): Json<SourceSpec>,
) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    let taken = app.store.slugs().await.unwrap_or_default();
    if let Err(e) = validate_spec(&mut spec, &taken) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }
    match create_source(&app, &spec).await {
        Ok(id) => (
            StatusCode::CREATED,
            Json(serde_json::json!({ "id": id, "slug": spec.slug })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn api_get(State(app): State<Arc<App>>, Path(id): Path<i64>, headers: HeaderMap) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    match app.store.source(id).await {
        Ok(Some(s)) => Json(view_of(&app, &s).await).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "no such source").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_patch(
    State(app): State<Arc<App>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Json(mut spec): Json<SourceSpec>,
) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    let Ok(Some(existing)) = app.store.source(id).await else {
        return (StatusCode::NOT_FOUND, "no such source").into_response();
    };
    let taken: Vec<String> = app
        .store
        .slugs()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s != &existing.slug)
        .collect();
    if let Err(e) = validate_spec(&mut spec, &taken) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response();
    }
    // A slug collision with a different source would break that source's feed.
    if spec.slug != existing.slug {
        if let Ok(Some(other)) = app.store.source_by_slug(&spec.slug).await {
            if other.id != id {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": format!("the slug `{}` is taken", spec.slug) })),
                )
                    .into_response();
            }
        }
    }
    let kind = match kind_for(&app, &spec).await {
        Ok(k) => k,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e })),
            )
                .into_response()
        }
    };
    match app.store.update_source(id, &spec, kind).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_delete(
    State(app): State<Arc<App>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    match app.store.delete_source(id).await {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => (StatusCode::NOT_FOUND, "no such source").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// The five source actions, shared by the JSON API and the dashboard buttons.
async fn run_action(app: &App, id: i64, action: &str) -> Result<(), (StatusCode, String)> {
    let source = app
        .store
        .source(id)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or((StatusCode::NOT_FOUND, "no such source".to_string()))?;
    let host = source.url.host_str().unwrap_or_default().to_string();

    let outcome = match action {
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
        other => return Err((StatusCode::BAD_REQUEST, format!("unknown action `{other}`"))),
    };
    outcome.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

async fn api_action(
    State(app): State<Arc<App>>,
    Path((id, action)): Path<(i64, String)>,
    headers: HeaderMap,
) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    match run_action(&app, id, &action).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err((code, message)) => {
            (code, Json(serde_json::json!({ "error": message }))).into_response()
        }
    }
}

// ----------------------------------------------------------------- dashboard

const STYLE: &str = r#"
:root { color-scheme: light dark; --edge: color-mix(in srgb, currentColor 18%, transparent); }
body { font: 16px/1.5 system-ui, sans-serif; margin: 0 auto; max-width: 52rem; padding: 1.5rem; }
h1 { font-size: 1.3rem; }
h1 a { color: inherit; text-decoration: none; }
.card { border: 1px solid var(--edge); border-radius: 8px; padding: 1rem; margin-bottom: 1rem; }
.card h2 { font-size: 1.05rem; margin: 0 0 .25rem; }
.meta { font-size: .85rem; opacity: .75; font-weight: normal; }
.badge { font-size: .75rem; border: 1px solid var(--edge); border-radius: 999px; padding: .1rem .5rem; }
.badge.warn { border-color: #c0392b; color: #c0392b; }
.err { color: #c0392b; }
label { display: block; margin: .6rem 0; font-weight: 600; font-size: .9rem; }
label.row { font-weight: normal; display: flex; gap: .4rem; align-items: center; }
input, select, textarea { width: 100%; font: inherit; padding: .35rem; border: 1px solid var(--edge);
  border-radius: 4px; background: transparent; color: inherit; font-weight: normal; }
label.row input { width: auto; }
.grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(13rem, 1fr)); gap: 0 1rem; }
button { font: inherit; padding: .4rem .9rem; border-radius: 6px; border: 1px solid var(--edge);
  background: transparent; color: inherit; cursor: pointer; }
button:hover { border-color: currentColor; }
form.inline { display: inline; }
.actions { display: flex; flex-wrap: wrap; gap: .4rem; margin-top: .6rem; }
table { width: 100%; border-collapse: collapse; font-size: .9rem; }
td { border-top: 1px solid var(--edge); padding: .35rem .4rem; vertical-align: top; }
summary { cursor: pointer; font-weight: 600; }
.article { border-top: 1px solid var(--edge); margin-top: .6rem; padding-top: .6rem;
  max-height: 24rem; overflow-y: auto; }
.article img { max-width: 100%; height: auto; }
.htmx-indicator { opacity: 0; }
.htmx-request .htmx-indicator, .htmx-request.htmx-indicator { opacity: 1; }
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
        let pause_or_resume = if v.state == "paused" {
            ("resume", "Resume")
        } else {
            ("pause", "Pause")
        };
        let mut buttons = String::new();
        for (action, label) in [
            pause_or_resume,
            ("release-now", "Release now"),
            ("recrawl", "Re-crawl"),
            ("reset", "Reset"),
        ] {
            buttons.push_str(&format!(
                r#"<form class="inline" method="post" action="/ui/sources/{id}/{action}"><button>{label}</button></form>"#,
                id = v.id,
            ));
        }
        cards.push_str(&format!(
            r#"<div class="card">
  <h2>{name} <span class="badge">{state}</span> <span class="badge">{kind}</span></h2>
  <p class="meta">{released} of {total} released{eta}</p>
  <p class="meta">{filtered} filtered &middot; {failed} failed</p>
  <input value="{feed}" readonly onclick="this.select()">
  {error}
  <div class="actions">{buttons}</div>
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
            r#"<p class="meta">No sources yet. Add one, or put it in <code>sources.toml</code> in the data directory and restart.</p>"#,
        );
    }

    let body = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Backfeed</title><style>{STYLE}</style></head>
<body><h1>Backfeed</h1>
<p><a href="/add"><button type="button">Add a source</button></a></p>
{cards}
<p class="meta"><a href="/opml">OPML</a> &middot; <a href="/api/sources">API</a></p>
</body></html>"#
    );
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

// ----------------------------------------------------------- add-source page

/// Renders the preview as the fragment htmx swaps into the page.
fn preview_fragment(p: &Preview) -> String {
    let mut rows = String::new();
    for c in &p.candidates {
        let date = c
            .published_at
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| "no date".into());
        let title = c
            .title
            .clone()
            .unwrap_or_else(|| "(title comes from the page)".into());
        let badge = match c.verdict.as_str() {
            "keep" => String::new(),
            other => format!(
                r#" <span class="badge warn">{}{}</span>"#,
                html_escape(other),
                c.reason
                    .as_deref()
                    .map(|r| format!(": {}", html_escape(r)))
                    .unwrap_or_default()
            ),
        };
        rows.push_str(&format!(
            r#"<tr><td class="meta">{date}</td><td>{}{badge}<br><span class="meta">{}</span></td></tr>"#,
            html_escape(&title),
            html_escape(&c.url),
        ));
    }
    if p.candidates.is_empty() {
        rows.push_str(
            r#"<tr><td colspan="2">Nothing found. Try the other strategy, or set a link selector.</td></tr>"#,
        );
    }

    let found = if p.capped {
        format!("{}+ items found", p.found)
    } else {
        format!("{} items found", p.found)
    };

    let article = match (&p.article, &p.article_error) {
        (Some(a), _) => format!(
            r#"<h3>{}</h3>
<p class="meta">{} words{}{}</p>
<div class="article">{}</div>"#,
            html_escape(a.title.as_deref().unwrap_or("Untitled")),
            a.word_count,
            a.published_at
                .map(|d| format!(" &middot; {}", d.format("%-d %b %Y")))
                .unwrap_or_default(),
            a.author
                .as_deref()
                .map(|x| format!(" &middot; {}", html_escape(x)))
                .unwrap_or_default(),
            a.content_html,
        ),
        (None, Some(e)) => format!(
            r#"<p class="err">No article rendered: {}</p>"#,
            html_escape(e)
        ),
        (None, None) => String::new(),
    };

    format!(
        r#"<div class="card">
  <p><span class="badge">{kind}</span> <span class="meta">{found}</span></p>
  <table>{rows}</table>
</div>
<div class="card">{article}</div>"#,
        kind = html_escape(&p.detected_kind),
    )
}

async fn ui_preview(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Form(form): Form<SourceForm>,
) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    let body = match form.to_preview_request() {
        Err(e) => format!(
            r#"<div class="card err">{}</div>"#,
            html_escape(&e.to_string())
        ),
        Ok(req) => match preview::run(&app.fetcher, &app.registry, &req).await {
            Ok(p) => preview_fragment(&p),
            Err(e) => format!(
                r#"<div class="card err">{}</div>"#,
                html_escape(&e.to_string())
            ),
        },
    };
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

async fn ui_create(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Form(form): Form<SourceForm>,
) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    if !same_origin(&headers) {
        return forbidden_origin();
    }
    let taken = app.store.slugs().await.unwrap_or_default();
    let spec = match form.to_spec(&taken) {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                format!(
                    r#"<div class="card err">{}</div>"#,
                    html_escape(&e.to_string())
                ),
            )
                .into_response()
        }
    };
    match create_source(&app, &spec).await {
        // htmx follows this header, so the browser lands on the dashboard.
        Ok(_) => ([("HX-Redirect", "/")], "created").into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            format!(r#"<div class="card err">{}</div>"#, html_escape(&e)),
        )
            .into_response(),
    }
}

/// The dashboard buttons post here and the browser returns to the dashboard.
async fn ui_action(
    State(app): State<Arc<App>>,
    Path((id, action)): Path<(i64, String)>,
    headers: HeaderMap,
) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    if !same_origin(&headers) {
        return forbidden_origin();
    }
    let response = run_action(&app, id, &action).await;
    match response {
        Ok(()) => Redirect::to("/").into_response(),
        Err((code, message)) => (code, message).into_response(),
    }
}

const ADD_PAGE: &str = r##"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Add a source · Backfeed</title><style>__STYLE__</style>
<script src="/static/htmx.min.js"></script></head>
<body>
<h1><a href="/">Backfeed</a> &rsaquo; Add a source</h1>

<form id="src" hx-post="/ui/sources" hx-target="#result" hx-swap="innerHTML">
  <div class="card">
    <label>Site section URL
      <input name="url" type="url" required placeholder="https://magic.wizards.com/en/news/magic-story">
    </label>
    <label>Name
      <input name="name" required placeholder="MTG Story Archive">
    </label>
    <label>Slug <span class="meta">in the feed URL, generated from the name when blank</span>
      <input name="slug" placeholder="mtg-story">
    </label>
    <label>Strategy
      <select name="discovery_kind">
        <option value="auto">auto: sitemap, then listing</option>
        <option value="sitemap">sitemap</option>
        <option value="listing">listing</option>
      </select>
    </label>
    <label>Path prefix <span class="meta">set this, or index and tag pages arrive as articles</span>
      <input name="path_prefix" placeholder="/en/news/magic-story">
    </label>
    <button type="button" hx-post="/ui/preview" hx-include="#src" hx-target="#preview"
            hx-swap="innerHTML" hx-indicator="#spin">Preview</button>
    <span id="spin" class="htmx-indicator meta">crawling, this is rate limited&hellip;</span>
  </div>

  <details class="card">
    <summary>Advanced</summary>
    <p class="meta">Each change re-runs the preview when you press it again.</p>
    <div class="grid">
      <label>link_selector<input name="link_selector" placeholder="a.story-link"></label>
      <label>next_selector<input name="next_selector" placeholder="a.next"></label>
      <label>content_selector<input name="content_selector" placeholder=".article-body"></label>
      <label>title_selector<input name="title_selector"></label>
      <label>date_selector<input name="date_selector"></label>
      <label>series_selector<input name="series_selector"></label>
      <label>max_articles<input name="max_articles" placeholder="5000"></label>
      <label>max_pages<input name="max_pages" placeholder="500"></label>
      <label>rate_limit_ms<input name="rate_limit_ms" placeholder="3000"></label>
      <label>min_words<input name="min_words" placeholder="250"></label>
      <label>page_param<input name="page_param" placeholder="page"></label>
      <label>pdf_mode
        <select name="pdf_mode"><option value="link">link</option><option value="block">block</option></select>
      </label>
    </div>
    <label>remove_selectors <span class="meta">one per line, added to the defaults</span>
      <textarea name="remove_selectors" rows="2"></textarea></label>
    <label>blocked_domains <span class="meta">one per line, added to the global list</span>
      <textarea name="blocked_domains" rows="2"></textarea></label>
    <label>allowed_domains <span class="meta">these beat the blocklist</span>
      <textarea name="allowed_domains" rows="2"></textarea></label>
    <label>title_exclude <span class="meta">drop titles containing these</span>
      <textarea name="title_exclude" rows="2"></textarea></label>
    <label>obey robots.txt
      <select name="obey_robots">
        <option value="on">yes</option>
        <option value="off">no, and I know what that means</option>
      </select>
    </label>
  </details>

  <div class="card">
    <strong>Release</strong>
    <div class="grid">
      <label>backfill
        <select name="backfill_mode">
          <option value="full">full</option><option value="recent">recent</option><option value="none">none</option>
        </select>
      </label>
      <label>items_per_release<input name="items_per_release" placeholder="1"></label>
      <label>schedule<input name="schedule" placeholder="daily 07:00"></label>
      <label>order
        <select name="order">
          <option value="oldest_first">oldest first</option>
          <option value="newest_first">newest first</option>
          <option value="random">random</option>
          <option value="series_then_date">series then date</option>
        </select>
      </label>
      <label>new items
        <select name="new_items">
          <option value="immediate">immediate</option><option value="digest">digest</option>
          <option value="append">append</option><option value="ignore">ignore</option>
        </select>
      </label>
      <label>poll_interval_min<input name="poll_interval_min" placeholder="360"></label>
      <label>timezone<input name="timezone" placeholder="America/Chicago"></label>
      <label>feed_window<input name="feed_window" placeholder="30"></label>
    </div>
    <label class="row"><input type="checkbox" name="catch_up"> catch up on missed releases</label>
  </div>

  <div class="card">
    <button type="submit">Save and start crawling</button>
    <span class="meta">Discovery starts right away.</span>
  </div>
</form>

<div id="result"></div>
<div id="preview"></div>
</body></html>"##;

async fn add_page(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if !authorized(&app, &headers) {
        return unauthorized();
    }
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        ADD_PAGE.replace("__STYLE__", STYLE),
    )
        .into_response()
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
