# M2 scope, first pass (built)

A cut of M2 from [SPEC.md](SPEC.md), agreed 6 Dec 2026. The goal is to stop editing `sources.toml` and restarting the process to add a site. The rest of M2, the source detail page and the settings page, comes later.

## In

- `POST /api/preview`: takes a URL and any settings, detects the strategy, and returns up to 10 candidates with dates plus one extracted article. Saves nothing.
- `POST /api/sources`: creates a source from the same payload and queues discovery, so a new site needs no file edit and no restart.
- `GET` / `PATCH` / `DELETE /api/sources/{id}`.
- An add-source page: paste a URL and a name, see the preview, open an advanced panel for the selector and filter overrides, re-run the preview on change, then save with the lane settings.
- Dashboard buttons for the actions the API already has: pause, resume, recrawl, reset, release now.

## Out

- The source detail page and its Queue, Released, Filtered and Failed tabs.
- The settings page, the editable domain blocklist and the backup download.
- Article row actions.

## Decisions

- htmx, vendored as one script file with no build step, drives the preview re-run and the action buttons. The pages stay hand-rolled string templates, so there is one rendering approach rather than two. The spec's askama choice is deferred until the page count makes it pay.
- The seed file keeps working. It is how a source gets in on a fresh container, and the UI becomes the second way rather than the replacement.
- A slug is generated from the name and stays editable, since it is in the feed URL.

## Done when

A new archive source can be added from a phone browser in under two minutes with no file edits, and its first article reaches FreshRSS.

## Known M1 loose end to fold in

Done. `catch_up` is honored, and `LaneState` carries the tick's clock so a policy never reads the wall clock itself.

## Still open after this pass

`finish_by` and `crawl_budget_min` are read from settings and never acted on. Both are M3 items in [SPEC.md](SPEC.md), and both default to none, so nothing misbehaves until someone sets them.
