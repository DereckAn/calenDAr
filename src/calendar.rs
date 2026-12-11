//! Calendar sync: fetch ICS feeds, expand recurring events, cache them in SQLite.

use std::{collections::HashSet, time::Duration};

use chrono::{DateTime, Days, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use icalendar::{
    Calendar, CalendarComponent, CalendarDateTime, Component, DatePerhapsTime, EventLike,
    EventStatus,
};
use sqlx::SqlitePool;

/// One occurrence of an event, times in Unix seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub uid: String,
    pub title: String,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
}

/// Local midnight of `date`, as UTC.
pub(crate) fn local_midnight(date: NaiveDate) -> DateTime<Utc> {
    local_to_utc(date.and_hms_opt(0, 0, 0).expect("midnight exists"))
}

/// A wall-clock time in the laptop's time zone (TZ), as UTC.
pub(crate) fn local_to_utc(naive: NaiveDateTime) -> DateTime<Utc> {
    Local
        .from_local_datetime(&naive)
        .earliest()
        .unwrap_or_else(|| Local.from_utc_datetime(&naive)) // inside a DST gap
        .with_timezone(&Utc)
}

/// Any ICS date or date-time as UTC. Unknown TZIDs (e.g. Windows names from
/// Outlook) and floating times are read as the laptop's local time.
fn to_utc(dpt: &DatePerhapsTime) -> DateTime<Utc> {
    match dpt {
        DatePerhapsTime::Date(d) => local_midnight(*d),
        DatePerhapsTime::DateTime(CalendarDateTime::Utc(dt)) => *dt,
        DatePerhapsTime::DateTime(CalendarDateTime::Floating(naive)) => local_to_utc(*naive),
        DatePerhapsTime::DateTime(CalendarDateTime::WithTimezone { date_time, tzid }) => {
            match tzid.parse::<chrono_tz::Tz>() {
                Ok(tz) => tz
                    .from_local_datetime(date_time)
                    .earliest()
                    .map_or_else(|| local_to_utc(*date_time), |dt| dt.with_timezone(&Utc)),
                Err(_) => local_to_utc(*date_time),
            }
        }
    }
}

/// Today's local midnight and the next one, as Unix seconds.
pub fn today_bounds() -> (i64, i64) {
    let today = Local::now().date_naive();
    let tomorrow = today + Days::new(1);
    (
        local_midnight(today).timestamp(),
        local_midnight(tomorrow).timestamp(),
    )
}

/// Every occurrence that overlaps `[from, to)`. Handles RRULE + EXDATE (via
/// icalendar/rrule), moved or cancelled occurrences (RECURRENCE-ID) and
/// all-day events.
pub fn parse_ics(text: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Event>, String> {
    let calendar: Calendar = text.parse()?;
    let events: Vec<_> = calendar
        .components
        .iter()
        .filter_map(|c| match c {
            CalendarComponent::Event(e) => Some(e),
            _ => None,
        })
        .collect();

    // Occurrences replaced by their own VEVENT (moved or cancelled): (uid, original start).
    let overridden: HashSet<(&str, i64)> = events
        .iter()
        .filter_map(|e| Some((e.get_uid()?, to_utc(&e.get_recurrence_id()?).timestamp())))
        .collect();

    let mut out = Vec::new();
    for e in events {
        if e.get_status() == Some(EventStatus::Cancelled) {
            continue;
        }
        let Some(start) = e.get_start() else { continue };
        let all_day = matches!(start, DatePerhapsTime::Date(_));
        let first = to_utc(&start);
        let length = match e.get_end() {
            Some(end) => (to_utc(&end) - first).max(chrono::Duration::zero()),
            None if all_day => chrono::Duration::days(1),
            None => chrono::Duration::zero(),
        };
        let uid = e.get_uid().unwrap_or_default();
        let title = e.get_summary().unwrap_or("(no title)").trim().to_string();

        let starts: Vec<DateTime<Utc>> = if e.property_value("RRULE").is_none() {
            vec![first]
        } else {
            match e.get_recurrence() {
                Ok(set) => {
                    let tz = rrule::Tz::UTC;
                    set.after(tz.from_utc_datetime(&(from - length).naive_utc()))
                        .before(tz.from_utc_datetime(&to.naive_utc()))
                        .all(500)
                        .dates
                        .into_iter()
                        .map(|d| d.with_timezone(&Utc))
                        .collect()
                }
                Err(err) => {
                    eprintln!("calendar: skipping recurring event {title:?}: {err}");
                    continue;
                }
            }
        };

        let is_override = e.get_recurrence_id().is_some();
        for s in starts {
            let end = s + length;
            let overlaps = s < to && (end > from || (end == s && s >= from));
            if overlaps && (is_override || !overridden.contains(&(uid, s.timestamp()))) {
                out.push(Event {
                    uid: uid.to_string(),
                    title: title.clone(),
                    start: s.timestamp(),
                    end: end.timestamp(),
                    all_day,
                });
            }
        }
    }
    out.sort_by_key(|e| (e.start, e.end));
    Ok(out)
}

/// Replaces one calendar's cached events in a single transaction.
async fn store(pool: &SqlitePool, calendar: i64, events: &[Event]) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM events WHERE calendar = ?")
        .bind(calendar)
        .execute(&mut *tx)
        .await?;
    for e in events {
        sqlx::query(
            "INSERT INTO events (calendar, uid, title, start_at, end_at, all_day) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(calendar)
        .bind(&e.uid)
        .bind(&e.title)
        .bind(e.start)
        .bind(e.end)
        .bind(e.all_day)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// Fetches every feed once. A feed that fails keeps its old rows.
async fn sync_once(pool: &SqlitePool, client: &reqwest::Client, urls: &[String]) {
    let today = Local::now().date_naive();
    let from = local_midnight(today - Days::new(1));
    let to = local_midnight(today + Days::new(2));

    for (i, url) in urls.iter().enumerate() {
        let text = match client
            .get(url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
        {
            Ok(resp) => resp.text().await,
            Err(e) => Err(e),
        };
        // Never log the URL: the private ICS address is a secret.
        let result = match text {
            Ok(text) => parse_ics(&text, from, to),
            Err(e) => Err(format!("fetch failed: {}", e.without_url())),
        };
        match result {
            Ok(events) => match store(pool, i as i64, &events).await {
                Ok(()) => println!("calendar {i}: {} events cached", events.len()),
                Err(e) => eprintln!("calendar {i}: store failed: {e}"),
            },
            Err(e) => eprintln!("calendar {i}: {e}"),
        }
    }
    // Calendars removed from CALENDAR_ICS_URLS.
    if let Err(e) = sqlx::query("DELETE FROM events WHERE calendar >= ?")
        .bind(urls.len() as i64)
        .execute(pool)
        .await
    {
        eprintln!("calendar: cleanup failed: {e}");
    }
}

/// Background task: sync now, then every 5 minutes.
pub fn spawn_sync(pool: SqlitePool, urls: Vec<String>) {
    tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("HTTP client");
        let mut every = tokio::time::interval(Duration::from_secs(5 * 60));
        loop {
            every.tick().await;
            sync_once(&pool, &client, &urls).await;
        }
    });
}

/// Today's cached events, all-day first.
pub async fn today(pool: &SqlitePool) -> sqlx::Result<Vec<Event>> {
    let (start, end) = today_bounds();
    between(pool, start, end).await
}

/// Cached events on `date`, all-day first. The cache holds yesterday to
/// tomorrow only, so other days come back empty.
pub async fn on(pool: &SqlitePool, date: NaiveDate) -> sqlx::Result<Vec<Event>> {
    let start = local_midnight(date).timestamp();
    let end = local_midnight(date + Days::new(1)).timestamp();
    between(pool, start, end).await
}

/// Events that overlap `[start, end)`, plus zero-length ones inside it.
async fn between(pool: &SqlitePool, start: i64, end: i64) -> sqlx::Result<Vec<Event>> {
    sqlx::query_as::<_, (String, String, i64, i64, bool)>(
        "SELECT uid, title, start_at, end_at, all_day FROM events
         WHERE start_at < ? AND (end_at > ? OR (end_at = start_at AND start_at >= ?))
         ORDER BY all_day DESC, start_at, end_at",
    )
    .bind(end)
    .bind(start)
    .bind(start)
    .fetch_all(pool)
    .await
    .map(|rows| {
        rows.into_iter()
            .map(|(uid, title, start, end, all_day)| Event {
                uid,
                title,
                start,
                end,
                all_day,
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/sample.ics");

    fn utc(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    /// Window: Monday 2026-01-12 and Tuesday 2026-01-13 (UTC midnights).
    fn events() -> Vec<Event> {
        parse_ics(
            FIXTURE,
            utc("2026-01-12T00:00:00Z"),
            utc("2026-01-14T00:00:00Z"),
        )
        .unwrap()
    }

    fn find<'a>(events: &'a [Event], title: &str) -> Vec<&'a Event> {
        events.iter().filter(|e| e.title == title).collect()
    }

    #[test]
    fn utc_and_tzid_events() {
        let ev = events();
        let dentist = find(&ev, "Dentist");
        assert_eq!(dentist.len(), 1);
        assert_eq!(dentist[0].start, utc("2026-01-12T16:00:00Z").timestamp());
        assert_eq!(dentist[0].end, utc("2026-01-12T17:00:00Z").timestamp());

        // 09:00 in Mexico City (UTC-6) = 15:00 UTC.
        let call = find(&ev, "Call with Ana");
        assert_eq!(call[0].start, utc("2026-01-13T15:00:00Z").timestamp());
    }

    #[test]
    fn all_day_event_is_local_midnight_to_midnight() {
        let ev = events();
        let holiday = find(&ev, "Holiday");
        assert_eq!(holiday.len(), 1);
        assert!(holiday[0].all_day);
        let day = NaiveDate::from_ymd_opt(2026, 1, 13).unwrap();
        assert_eq!(holiday[0].start, local_midnight(day).timestamp());
        assert_eq!(
            holiday[0].end,
            local_midnight(day + Days::new(1)).timestamp()
        );
    }

    #[test]
    fn daily_recurrence_respects_exdate_and_overrides() {
        let ev = events();
        // Daily at 07:00 UTC from Jan 5. In the window: Jan 12 is excluded
        // (EXDATE) and Jan 13 is moved to 08:00 by a RECURRENCE-ID override.
        let gym = find(&ev, "Gym");
        assert_eq!(gym.len(), 1, "{gym:?}");
        assert_eq!(gym[0].start, utc("2026-01-13T08:00:00Z").timestamp());
    }

    #[test]
    fn weekly_recurrence_and_cancelled_events() {
        let ev = events();
        // Weekly on Mondays at 18:00 UTC since Dec 1: only Jan 12 is in the window.
        let piano = find(&ev, "Piano lesson");
        assert_eq!(piano.len(), 1);
        assert_eq!(piano[0].start, utc("2026-01-12T18:00:00Z").timestamp());
        // STATUS:CANCELLED is dropped; events outside the window are not returned.
        assert!(find(&ev, "Cancelled meeting").is_empty());
        assert!(find(&ev, "Next month").is_empty());
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_ics("not a calendar", Utc::now(), Utc::now()).is_err());
    }

    #[tokio::test]
    async fn store_replaces_rows_and_today_reads_them() {
        let pool = crate::connect("sqlite::memory:").await.unwrap();
        let (start, _) = today_bounds();
        let ev = |title: &str, s: i64| Event {
            uid: title.into(),
            title: title.into(),
            start: start + s,
            end: start + s + 3600,
            all_day: false,
        };
        store(&pool, 0, &[ev("old", 3600)]).await.unwrap();
        store(&pool, 0, &[ev("new", 7200), ev("yesterday", -86_400)])
            .await
            .unwrap();
        let titles: Vec<_> = today(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.title)
            .collect();
        assert_eq!(titles, ["new"]);
    }
}
