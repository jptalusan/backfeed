//! The two release lanes and the ticker that drives them.
//!
//! `due` and `pick` take the clock as an argument, so both lanes are tested
//! against a fixed time with no sleeping.

use crate::core::*;
use crate::store::{Source, Store};
use anyhow::Result;
use chrono::{DateTime, Datelike, Days, Duration, NaiveTime, TimeZone, Utc, Weekday};
use chrono_tz::Tz;

/// The most recent time the schedule fired at or before `now`.
fn last_fire(now: DateTime<Utc>, tz: Tz, schedule: Schedule) -> Option<DateTime<Utc>> {
    match schedule {
        Schedule::EveryHours(_) => None,
        Schedule::DailyAt { .. } | Schedule::WeekdaysAt { .. } => {
            let time = schedule.time_of_day()?;
            let local = now.with_timezone(&tz);
            // Walk back day by day until a fire time is at or before now.
            for back in 0..8u64 {
                let date = local.date_naive() - Days::new(back);
                if matches!(schedule, Schedule::WeekdaysAt { .. })
                    && matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
                {
                    continue;
                }
                let fire = local_to_utc(tz, date, time)?;
                if fire <= now {
                    return Some(fire);
                }
            }
            None
        }
    }
}

fn local_to_utc(tz: Tz, date: chrono::NaiveDate, time: NaiveTime) -> Option<DateTime<Utc>> {
    let naive = date.and_time(time);
    tz.from_local_datetime(&naive)
        .earliest()
        .map(|d| d.with_timezone(&Utc))
}

/// How many scheduled fire times fall in `(since, now]`. One when nothing was
/// missed, more when the server was down across several of them.
fn missed_fires(
    now: DateTime<Utc>,
    tz: Tz,
    schedule: Schedule,
    since: Option<DateTime<Utc>>,
) -> usize {
    let Some(since) = since else { return 1 };
    match schedule {
        Schedule::EveryHours(hours) => {
            let elapsed = (now - since).num_hours();
            (elapsed / hours.max(1)).max(1) as usize
        }
        Schedule::DailyAt { .. } | Schedule::WeekdaysAt { .. } => {
            let Some(time) = schedule.time_of_day() else {
                return 1;
            };
            let local_now = now.with_timezone(&tz);
            let mut fires = 0usize;
            // A year of days is plenty, and it bounds the walk.
            for back in 0..366u64 {
                let date = local_now.date_naive() - Days::new(back);
                if matches!(schedule, Schedule::WeekdaysAt { .. })
                    && matches!(date.weekday(), Weekday::Sat | Weekday::Sun)
                {
                    continue;
                }
                let Some(fire) = local_to_utc(tz, date, time) else {
                    continue;
                };
                if fire > now {
                    continue;
                }
                if fire <= since {
                    break;
                }
                fires += 1;
            }
            fires.max(1)
        }
    }
}

// ------------------------------------------------------------ backfill lane

pub struct BackfillPolicy {
    pub cfg: BackfillCfg,
}

impl ReleasePolicy for BackfillPolicy {
    fn due(&self, now: DateTime<Utc>, state: &LaneState) -> bool {
        if self.cfg.mode == BackfillMode::None {
            return false;
        }
        match self.cfg.schedule {
            Schedule::EveryHours(hours) => match state.last_released_at {
                None => true,
                Some(last) => now - last >= Duration::hours(hours),
            },
            _ => {
                let Some(fire) = last_fire(now, state.timezone, self.cfg.schedule) else {
                    return false;
                };
                state.last_released_at.map(|l| l < fire).unwrap_or(true)
            }
        }
    }

    fn pick(&self, queue: &[QueuedArticle], state: &LaneState) -> Vec<ArticleId> {
        let mut items: Vec<&QueuedArticle> = queue.iter().collect();
        match self.cfg.order {
            ReleaseOrder::OldestFirst => {
                items.sort_by_key(|a| (a.published_at, a.discovered_order))
            }
            ReleaseOrder::NewestFirst => {
                items.sort_by_key(|a| (a.published_at, a.discovered_order));
                items.reverse();
            }
            ReleaseOrder::SeriesThenDate => {
                items.sort_by(|a, b| {
                    a.series
                        .cmp(&b.series)
                        .then(a.published_at.cmp(&b.published_at))
                        .then(a.discovered_order.cmp(&b.discovered_order))
                });
            }
            ReleaseOrder::Random => {
                // Deterministic shuffle keyed on the id, which needs no RNG crate.
                items.sort_by_key(|a| {
                    let mut h = a.id as u64;
                    h ^= h >> 33;
                    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
                    h
                });
            }
        }
        if let Some(start) = self.cfg.start_from_date {
            items.retain(|a| a.published_at.map(|p| p >= start).unwrap_or(true));
        }
        // With catch_up off a missed window still releases one batch. With it on
        // every window missed while the server was down releases its batch.
        let batches = if self.cfg.catch_up {
            missed_fires(
                state.now,
                state.timezone,
                self.cfg.schedule,
                state.last_released_at,
            )
        } else {
            1
        };
        let take = self.cfg.items_per_release.max(1).saturating_mul(batches);
        items.into_iter().take(take).map(|a| a.id).collect()
    }
}

impl BackfillPolicy {
    /// Articles per release needed to empty `remaining` by `finish_by`.
    pub fn rate_for_finish_by(
        &self,
        now: DateTime<Utc>,
        remaining: usize,
        finish_by: DateTime<Utc>,
    ) -> usize {
        if remaining == 0 || finish_by <= now {
            return remaining.max(1);
        }
        let releases = match self.cfg.schedule {
            Schedule::EveryHours(h) => (finish_by - now).num_hours() / h.max(1),
            _ => (finish_by - now).num_days(),
        }
        .max(1) as usize;
        remaining.div_ceil(releases)
    }

    /// When the backfill lane will finish at the current rate.
    pub fn eta(&self, now: DateTime<Utc>, remaining: usize) -> Option<DateTime<Utc>> {
        if remaining == 0 {
            return None;
        }
        let per = self.cfg.items_per_release.max(1);
        let releases = remaining.div_ceil(per) as i64;
        let span = match self.cfg.schedule {
            Schedule::EveryHours(h) => Duration::hours(h * releases),
            _ => Duration::days(releases),
        };
        Some(now + span)
    }
}

// --------------------------------------------------------------- fresh lane

pub struct FreshPolicy {
    pub cfg: FreshCfg,
}

impl ReleasePolicy for FreshPolicy {
    fn due(&self, now: DateTime<Utc>, state: &LaneState) -> bool {
        match self.cfg.new_items {
            NewItems::Immediate => true,
            NewItems::Ignore | NewItems::Append => false,
            NewItems::Digest => {
                let Ok(time) = NaiveTime::parse_from_str(&self.cfg.digest_time, "%H:%M") else {
                    return false;
                };
                let schedule = Schedule::DailyAt {
                    hour: time.hour(),
                    minute: time.minute(),
                };
                let Some(fire) = last_fire(now, state.timezone, schedule) else {
                    return false;
                };
                state.last_released_at.map(|l| l < fire).unwrap_or(true)
            }
        }
    }

    fn pick(&self, queue: &[QueuedArticle], _state: &LaneState) -> Vec<ArticleId> {
        let mut items: Vec<&QueuedArticle> = queue.iter().collect();
        items.sort_by_key(|a| (a.published_at, a.discovered_order));
        let limit = match self.cfg.new_items {
            NewItems::Digest => self.cfg.digest_size.max(1),
            _ => items.len(),
        };
        items.into_iter().take(limit).map(|a| a.id).collect()
    }
}

use chrono::Timelike;

// ------------------------------------------------------------------ ticker

/// Checks both lanes of every active source and writes the releases that are due.
pub async fn tick(store: &Store, now: DateTime<Utc>) -> Result<usize> {
    let mut released = 0usize;
    for source in store.sources().await? {
        if source.state == SourceState::Paused {
            continue;
        }
        released += tick_source(store, &source, now).await?;
    }
    Ok(released)
}

async fn tick_source(store: &Store, source: &Source, now: DateTime<Utc>) -> Result<usize> {
    let mut count = 0usize;

    let backfill = BackfillPolicy {
        cfg: source.backfill.clone(),
    };
    let fresh = FreshPolicy {
        cfg: source.fresh.clone(),
    };
    let lanes: [(Lane, &dyn ReleasePolicy); 2] =
        [(Lane::Fresh, &fresh), (Lane::Backfill, &backfill)];

    for (lane, policy) in lanes {
        let state = LaneState {
            lane,
            last_released_at: store.last_release(source.id, lane).await?,
            timezone: source.timezone,
            now,
        };
        if !policy.due(now, &state) {
            continue;
        }
        let queue = store.queued(source.id, lane).await?;
        if queue.is_empty() {
            if lane == Lane::Backfill && store.queued_job_count(source.id).await? > 0 {
                tracing::warn!(
                    source = %source.slug,
                    "backfill tick came before any article finished fetching"
                );
            }
            continue;
        }
        let ids = policy.pick(&queue, &state);
        if ids.is_empty() {
            continue;
        }
        store
            .release(source.id, lane, source.guid_epoch, &ids, now)
            .await?;
        tracing::info!(source = %source.slug, lane = lane.as_str(), n = ids.len(), "released");
        count += ids.len();
    }

    // Queue the fresh lane behind the backfill lane when `append` is set.
    if source.fresh.new_items == NewItems::Append {
        let moved = store.queued(source.id, Lane::Fresh).await?;
        if !moved.is_empty() {
            sqlx::query("UPDATE articles SET lane = 'backfill' WHERE source_id = ? AND lane = 'fresh' AND status IN ('fetched','link_only')")
                .bind(source.id)
                .execute(store.pool())
                .await?;
        }
    }

    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn chicago() -> Tz {
        "America/Chicago".parse().unwrap()
    }

    fn state(lane: Lane, last: Option<&str>) -> LaneState {
        state_at(lane, last, "2026-06-10T12:00:00Z")
    }

    fn state_at(lane: Lane, last: Option<&str>, now: &str) -> LaneState {
        LaneState {
            lane,
            last_released_at: last.map(at),
            timezone: chicago(),
            now: at(now),
        }
    }

    fn queue(n: i64) -> Vec<QueuedArticle> {
        (0..n)
            .map(|i| QueuedArticle {
                id: i + 1,
                published_at: Some(at("2019-01-01T00:00:00Z") + Duration::days(i)),
                discovered_order: i,
                series: None,
            })
            .collect()
    }

    #[test]
    fn backfill_fires_once_per_day_at_the_local_time() {
        let p = BackfillPolicy {
            cfg: BackfillCfg::default(),
        };
        // 07:00 America/Chicago on 2026-06-10 is 12:00 UTC.
        // Yesterday's batch went out, so today waits for 12:00 UTC.
        let yesterday = state(Lane::Backfill, Some("2026-06-09T12:00:00Z"));
        assert!(!p.due(at("2026-06-10T11:59:00Z"), &yesterday));
        assert!(p.due(at("2026-06-10T12:00:00Z"), &yesterday));
        // Today's batch is already out, so it waits for tomorrow.
        let today = state(Lane::Backfill, Some("2026-06-10T12:00:00Z"));
        assert!(!p.due(at("2026-06-10T18:00:00Z"), &today));
        assert!(p.due(at("2026-06-11T12:00:00Z"), &today));
    }

    #[test]
    fn a_source_that_never_released_fires_on_the_first_tick() {
        let p = BackfillPolicy {
            cfg: BackfillCfg::default(),
        };
        // Added mid-morning, so the first item goes out now rather than tomorrow.
        assert!(p.due(at("2026-06-10T15:00:00Z"), &state(Lane::Backfill, None)));
    }

    #[test]
    fn a_missed_tick_releases_one_batch_not_every_missed_batch() {
        let p = BackfillPolicy {
            cfg: BackfillCfg::default(),
        };
        // Down for a week, back now. One fire window is pending.
        let s = state(Lane::Backfill, Some("2026-06-03T12:00:00Z"));
        assert!(p.due(at("2026-06-10T12:00:00Z"), &s));
        assert_eq!(p.pick(&queue(10), &s).len(), 1);
    }

    #[test]
    fn catch_up_releases_every_missed_batch() {
        let p = BackfillPolicy {
            cfg: BackfillCfg {
                items_per_release: 2,
                catch_up: true,
                ..Default::default()
            },
        };
        // Down for a week at 2 per day, so seven windows are owed.
        let s = state_at(
            Lane::Backfill,
            Some("2026-06-03T12:00:00Z"),
            "2026-06-10T12:00:00Z",
        );
        assert!(p.due(at("2026-06-10T12:00:00Z"), &s));
        assert_eq!(p.pick(&queue(40), &s).len(), 14);

        // Nothing missed, so it is one batch either way.
        let caught_up = state_at(
            Lane::Backfill,
            Some("2026-06-09T12:00:00Z"),
            "2026-06-10T12:00:00Z",
        );
        assert_eq!(p.pick(&queue(40), &caught_up).len(), 2);
    }

    #[test]
    fn a_dst_change_neither_skips_nor_repeats_a_day() {
        // US Central springs forward 8 Mar 2026 and falls back 1 Nov 2026.
        // Counting with absolute 24 hour steps skipped or doubled a date, so
        // these windows are counted off the calendar instead.
        let daily = Schedule::DailyAt { hour: 7, minute: 0 };
        let tz = chicago();

        // Four fire times in (6 Mar 07:00, 10 Mar 07:00]: 7, 8, 9 and 10 March.
        let fires = missed_fires(
            at("2026-03-10T12:00:00Z"),
            tz,
            daily,
            Some(at("2026-03-06T13:00:00Z")),
        );
        assert_eq!(fires, 4, "spring forward");

        // Four fire times in (30 Oct 07:00, 3 Nov 07:00]: 31 Oct, 1, 2 and 3 Nov.
        let fires = missed_fires(
            at("2026-11-03T13:00:00Z"),
            tz,
            daily,
            Some(at("2026-10-30T12:00:00Z")),
        );
        assert_eq!(fires, 4, "fall back");
    }

    #[test]
    fn backfill_takes_the_oldest_first() {
        let p = BackfillPolicy {
            cfg: BackfillCfg {
                items_per_release: 3,
                ..Default::default()
            },
        };
        let s = state(Lane::Backfill, None);
        assert_eq!(p.pick(&queue(10), &s), vec![1, 2, 3]);

        let newest = BackfillPolicy {
            cfg: BackfillCfg {
                items_per_release: 2,
                order: ReleaseOrder::NewestFirst,
                ..Default::default()
            },
        };
        assert_eq!(newest.pick(&queue(10), &s), vec![10, 9]);
    }

    #[test]
    fn every_n_hours_waits_the_interval() {
        let p = BackfillPolicy {
            cfg: BackfillCfg {
                schedule: Schedule::EveryHours(6),
                ..Default::default()
            },
        };
        let s = state(Lane::Backfill, Some("2026-06-10T00:00:00Z"));
        assert!(!p.due(at("2026-06-10T05:00:00Z"), &s));
        assert!(p.due(at("2026-06-10T06:00:00Z"), &s));
    }

    #[test]
    fn backfill_none_never_fires() {
        let p = BackfillPolicy {
            cfg: BackfillCfg {
                mode: BackfillMode::None,
                ..Default::default()
            },
        };
        assert!(!p.due(at("2026-06-10T12:00:00Z"), &state(Lane::Backfill, None)));
    }

    #[test]
    fn fresh_immediate_releases_the_whole_queue() {
        let p = FreshPolicy {
            cfg: FreshCfg::default(),
        };
        let s = state(Lane::Fresh, Some("2026-06-10T11:00:00Z"));
        assert!(p.due(at("2026-06-10T11:01:00Z"), &s));
        assert_eq!(p.pick(&queue(4), &s), vec![1, 2, 3, 4]);
    }

    #[test]
    fn fresh_digest_fires_daily_and_caps_the_batch() {
        let p = FreshPolicy {
            cfg: FreshCfg {
                new_items: NewItems::Digest,
                digest_time: "07:00".into(),
                digest_size: 2,
            },
        };
        let yesterday = state(Lane::Fresh, Some("2026-06-09T12:00:00Z"));
        assert!(!p.due(at("2026-06-10T11:00:00Z"), &yesterday));
        assert!(p.due(at("2026-06-10T12:00:00Z"), &yesterday));
        assert_eq!(p.pick(&queue(5), &yesterday), vec![1, 2]);
    }

    #[test]
    fn fresh_ignore_and_append_never_fire() {
        for mode in [NewItems::Ignore, NewItems::Append] {
            let p = FreshPolicy {
                cfg: FreshCfg {
                    new_items: mode,
                    ..Default::default()
                },
            };
            assert!(!p.due(at("2026-06-10T12:00:00Z"), &state(Lane::Fresh, None)));
        }
    }

    #[test]
    fn eta_counts_one_release_per_day() {
        let p = BackfillPolicy {
            cfg: BackfillCfg::default(),
        };
        let now = at("2026-06-10T12:00:00Z");
        assert_eq!(p.eta(now, 0), None);
        assert_eq!(p.eta(now, 5), Some(now + Duration::days(5)));
    }

    #[test]
    fn finish_by_sets_the_rate() {
        let p = BackfillPolicy {
            cfg: BackfillCfg::default(),
        };
        let now = at("2026-06-10T12:00:00Z");
        assert_eq!(p.rate_for_finish_by(now, 100, now + Duration::days(10)), 10);
        assert_eq!(p.rate_for_finish_by(now, 5, now + Duration::days(10)), 1);
    }
}
