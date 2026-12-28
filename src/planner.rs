//! "Plan my day" (#58): Claude suggests a time for each of the day's tasks,
//! the server checks every suggestion, and the good ones wait as drafts
//! until I accept, edit or reject them on the day view.

use chrono::{Days, Local, NaiveDate, NaiveTime, TimeZone};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;

use crate::{
    calendar::{self, local_midnight, local_to_utc},
    claude::Claude,
    routine,
    tasks::{self, Task},
    tv::DayRange,
};

/// A scheduled task with no length takes this long.
const DEFAULT_MIN: i64 = 30;
const REASON_MAX: usize = 200;

/// A checked suggestion waiting for me.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Draft {
    pub task_id: i64,
    /// Unix seconds.
    pub start_at: i64,
    pub duration_min: i64,
    pub reason: String,
}

/// Time already taken on the day.
#[derive(Debug, Clone, PartialEq)]
struct Fixed {
    kind: &'static str,
    title: String,
    start: i64,
    end: i64,
}

/// What Claude plans with, and what its answer is checked against.
#[derive(Debug)]
struct Day {
    date: NaiveDate,
    /// Suggestions must fit between these (Unix seconds).
    from: i64,
    to: i64,
    fixed: Vec<Fixed>,
    all_day: Vec<String>,
    tasks: Vec<Task>,
}

/// Why there are no suggestions.
#[derive(Debug)]
pub enum PlanError {
    NoKey,
    /// Nothing to plan, or no time left; says which.
    Nothing(&'static str),
    Claude(String),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for PlanError {
    fn from(e: sqlx::Error) -> Self {
        PlanError::Db(e)
    }
}

/// Open tasks that need a time on `date`. On `today` that includes overdue
/// ones, also when the time they had was on an earlier day.
async fn candidates(
    pool: &SqlitePool,
    date: NaiveDate,
    today: NaiveDate,
) -> sqlx::Result<Vec<Task>> {
    if date != today {
        return tasks::unscheduled_on(pool, date, false).await;
    }
    let midnight = local_midnight(date).timestamp();
    let mut open = tasks::today(pool, date).await?;
    open.retain(|t| t.status != "done" && t.scheduled_start.is_none_or(|s| s < midnight));
    Ok(open)
}

/// `min` minutes after midnight on the wall clock (24:00 is the next day).
fn at_minute(date: NaiveDate, min: u32) -> i64 {
    match NaiveTime::from_hms_opt(min / 60, min % 60, 0) {
        Some(t) => local_to_utc(date.and_time(t)).timestamp(),
        None => local_midnight(date + Days::new(1)).timestamp(),
    }
}

/// The first 5-minute mark at least 5 minutes away, so a suggestion isn't
/// already in the past when I read it.
fn soonest(now: i64) -> i64 {
    (now + 5 * 60 + 299).div_euclid(300) * 300
}

async fn gather(
    pool: &SqlitePool,
    range: DayRange,
    date: NaiveDate,
    today: NaiveDate,
    now: i64,
) -> sqlx::Result<Day> {
    let (events, all_day): (Vec<_>, Vec<_>) = calendar::on(pool, date)
        .await?
        .into_iter()
        .partition(|e| !e.all_day);
    let blocks = routine::day(pool, date, now).await?;
    let scheduled = tasks::scheduled_on(pool, date).await?;

    let mut fixed: Vec<Fixed> = events
        .into_iter()
        .map(|e| Fixed {
            kind: "calendar event",
            title: e.title,
            start: e.start,
            end: e.end,
        })
        .chain(blocks.into_iter().filter(|b| !b.skipped).map(|b| Fixed {
            kind: "routine block",
            title: b.block.name,
            start: b.start,
            end: b.end,
        }))
        .chain(
            scheduled
                .into_iter()
                .filter(|t| t.status != "done")
                .filter_map(|t| {
                    let start = t.scheduled_start?;
                    Some(Fixed {
                        kind: "scheduled task",
                        title: t.title,
                        start,
                        end: start + t.duration_min.unwrap_or(DEFAULT_MIN) * 60,
                    })
                }),
        )
        .collect();
    fixed.sort_by_key(|f| (f.start, f.end));

    let start = at_minute(date, range.start);
    Ok(Day {
        date,
        from: if date == today {
            start.max(soonest(now))
        } else {
            start
        },
        to: at_minute(date, range.end),
        fixed,
        all_day: all_day.into_iter().map(|e| e.title).collect(),
        tasks: candidates(pool, date, today).await?,
    })
}

const SYSTEM: &str = "You plan one person's day. You get their open tasks, what already has a time \
(routine blocks, calendar events, scheduled tasks), and the hours you may use. \
Suggest a start and a length for each task in the free time around the fixed items. \
Rules: start no earlier than \"earliest_start\" and end no later than \"latest_end\"; \
never overlap a fixed item or another suggestion; suggest each task at most once, by its id; \
use the task's estimate as its length, or a realistic guess when it has none. \
Overdue tasks and near deadlines come first. Leave short breaks when there is room. \
If not everything fits, leave out what matters least instead of squeezing it in. \
Start on 5-minute marks. The reason is one short, plain sentence (at most 15 words) on why this time.";

fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["suggestions"],
        "properties": {
            "suggestions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["task_id", "start", "length_min", "reason"],
                    "properties": {
                        "task_id": { "type": "integer" },
                        "start": { "type": "string", "description": "24-hour HH:MM" },
                        "length_min": { "type": "integer" },
                        "reason": { "type": "string" }
                    }
                }
            }
        }
    })
}

/// The day as Claude reads it; every time is local.
fn prompt(day: &Day, now: i64) -> String {
    let local = |ts: i64, f: &str| {
        Local
            .timestamp_opt(ts, 0)
            .single()
            .map_or_else(String::new, |t| t.format(f).to_string())
    };
    // With the date when it isn't on the day ("24:00", events across midnight).
    let time = |ts: i64| {
        let same_day = local(ts, "%Y-%m-%d") == day.date.to_string();
        local(ts, if same_day { "%H:%M" } else { "%Y-%m-%d %H:%M" })
    };
    json!({
        "date": day.date.format("%A %Y-%m-%d").to_string(),
        "now": local(now, "%Y-%m-%d %H:%M"),
        "earliest_start": time(day.from),
        "latest_end": time(day.to),
        "all_day_events": day.all_day,
        "fixed": day.fixed.iter().map(|f| json!({
            "kind": f.kind,
            "title": f.title,
            "start": time(f.start),
            "end": time(f.end),
        })).collect::<Vec<_>>(),
        "tasks": day.tasks.iter().map(|t| json!({
            "id": t.id,
            "title": t.title,
            "project": t.project,
            "estimate_min": t.duration_min,
            "deadline": t.due_date,
            "overdue": t.is_overdue(day.date),
        })).collect::<Vec<_>>(),
    })
    .to_string()
}

#[derive(Deserialize)]
struct Answer {
    suggestions: Vec<Suggestion>,
}

#[derive(Deserialize)]
struct Suggestion {
    task_id: i64,
    start: String,
    length_min: i64,
    reason: String,
}

/// Keeps the suggestions that hold up: a task that was asked about (once),
/// inside the day and not in the past, and clear of the fixed items and of
/// the suggestions already kept. By start time.
fn check(day: &Day, answer: Value) -> Result<Vec<Draft>, String> {
    let answer: Answer =
        serde_json::from_value(answer).map_err(|e| format!("answer has the wrong shape: {e}"))?;
    let mut kept: Vec<Draft> = Vec::new();
    for s in answer.suggestions {
        let Ok(t) = NaiveTime::parse_from_str(s.start.trim(), "%H:%M") else {
            continue;
        };
        if !(1..=24 * 60).contains(&s.length_min) {
            continue;
        }
        let start = local_to_utc(day.date.and_time(t)).timestamp();
        let end = start + s.length_min * 60;
        let ok = day.tasks.iter().any(|t| t.id == s.task_id)
            && kept.iter().all(|d| d.task_id != s.task_id)
            && start >= day.from
            && end <= day.to
            && day.fixed.iter().all(|f| end <= f.start || start >= f.end)
            && kept
                .iter()
                .all(|d| end <= d.start_at || start >= d.start_at + d.duration_min * 60);
        if ok {
            kept.push(Draft {
                task_id: s.task_id,
                start_at: start,
                duration_min: s.length_min,
                reason: s.reason.trim().chars().take(REASON_MAX).collect(),
            });
        }
    }
    kept.sort_by_key(|d| d.start_at);
    Ok(kept)
}

/// Asks Claude to plan `date` (today or later) and stores the suggestions
/// that pass `check`, replacing that day's drafts. On an error the old drafts
/// stay.
pub async fn plan_day(
    pool: &SqlitePool,
    ai: Option<&Claude>,
    range: DayRange,
    date: NaiveDate,
    today: NaiveDate,
    now: i64,
) -> Result<(), PlanError> {
    let ai = ai.ok_or(PlanError::NoKey)?;
    let day = gather(pool, range, date, today, now).await?;
    if day.tasks.is_empty() {
        return Err(PlanError::Nothing("Every task on this day has a time."));
    }
    if day.from >= day.to {
        return Err(PlanError::Nothing("There is no time left in this day."));
    }
    let answer = ai
        .json(SYSTEM, &prompt(&day, now), schema())
        .await
        .map_err(PlanError::Claude)?;
    let found = check(&day, answer).map_err(PlanError::Claude)?;
    if found.is_empty() {
        return Err(PlanError::Nothing(
            "Claude found no time that fits these tasks.",
        ));
    }
    store(pool, date, today, &found).await?;
    Ok(())
}

async fn store(
    pool: &SqlitePool,
    date: NaiveDate,
    today: NaiveDate,
    found: &[Draft],
) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    // Drafts for earlier days are never shown again.
    sqlx::query("DELETE FROM plan_drafts WHERE date = ? OR date < ?")
        .bind(date.to_string())
        .bind(today.to_string())
        .execute(&mut *tx)
        .await?;
    for d in found {
        sqlx::query(
            "INSERT OR REPLACE INTO plan_drafts (task_id, date, start_at, duration_min, reason)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(d.task_id)
        .bind(date.to_string())
        .bind(d.start_at)
        .bind(d.duration_min)
        .bind(&d.reason)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// The day's drafts with their tasks, by start time. Leaves out tasks that
/// were finished, moved or given a time in the meantime.
pub async fn drafts(
    pool: &SqlitePool,
    date: NaiveDate,
    today: NaiveDate,
) -> sqlx::Result<Vec<(Draft, Task)>> {
    if date < today {
        return Ok(Vec::new());
    }
    let found: Vec<Draft> = sqlx::query_as(
        "SELECT task_id, start_at, duration_min, reason FROM plan_drafts
         WHERE date = ? ORDER BY start_at, task_id",
    )
    .bind(date.to_string())
    .fetch_all(pool)
    .await?;
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let open = candidates(pool, date, today).await?;
    Ok(found
        .into_iter()
        .filter_map(|d| {
            let t = open.iter().find(|t| t.id == d.task_id)?.clone();
            Some((d, t))
        })
        .collect())
}

/// Drops a task's draft: rejected, or the task got its time.
pub async fn drop_draft(pool: &SqlitePool, task_id: i64) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM plan_drafts WHERE task_id = ?")
        .bind(task_id)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATE: &str = "2026-03-10";

    fn date() -> NaiveDate {
        DATE.parse().unwrap()
    }

    fn at(h: u32, m: u32) -> i64 {
        at_minute(date(), h * 60 + m)
    }

    async fn pool() -> SqlitePool {
        crate::connect("sqlite::memory:").await.unwrap()
    }

    fn day_with(ids: &[i64], tasks: &[Task]) -> Day {
        let fixed = |start, end| Fixed {
            kind: "routine block",
            title: "Gym".into(),
            start,
            end,
        };
        Day {
            date: date(),
            from: at(9, 0),
            to: at(23, 0),
            // The 15:00 one has no length.
            fixed: vec![fixed(at(12, 0), at(13, 0)), fixed(at(15, 0), at(15, 0))],
            all_day: vec![],
            tasks: tasks
                .iter()
                .filter(|t| ids.contains(&t.id))
                .cloned()
                .collect(),
        }
    }

    fn s(id: i64, start: &str, len: i64) -> Value {
        json!({ "task_id": id, "start": start, "length_min": len, "reason": " why " })
    }

    #[tokio::test]
    async fn check_drops_bad_suggestions() {
        let pool = pool().await;
        for t in ["a", "b", "c"] {
            tasks::create_on(&pool, t, date(), None, None, 0)
                .await
                .unwrap();
        }
        let all = tasks::unscheduled_on(&pool, date(), false).await.unwrap();
        let day = day_with(&[1, 2], &all);
        let kept = |v: Vec<Value>| -> Vec<(i64, i64, i64)> {
            check(&day, json!({ "suggestions": v }))
                .unwrap()
                .into_iter()
                .map(|d| (d.task_id, d.start_at, d.duration_min))
                .collect()
        };

        // Touching the edges of the day and of a fixed item is fine.
        assert_eq!(
            kept(vec![s(2, "13:00", 60), s(1, "09:00", 180)]),
            [(1, at(9, 0), 180), (2, at(13, 0), 60)]
        );
        assert_eq!(kept(vec![s(1, "22:00", 60)]), [(1, at(22, 0), 60)]);

        for (why, bad) in [
            ("not asked about", s(3, "10:00", 30)),
            ("missing", s(99, "10:00", 30)),
            ("too early or past", s(1, "08:55", 30)),
            ("runs past the end", s(1, "22:30", 31)),
            ("overlaps the start", s(1, "11:30", 31)),
            ("inside a fixed item", s(1, "12:15", 15)),
            ("around a fixed item", s(1, "11:00", 180)),
            ("over a zero-length item", s(1, "14:45", 30)),
            ("not a time", s(1, "25:00", 30)),
            ("no length", s(1, "10:00", 0)),
            ("negative length", s(1, "10:00", -30)),
            ("huge length", s(1, "10:00", i64::MAX)),
        ] {
            assert!(kept(vec![bad]).is_empty(), "{why}");
        }

        // The first of two that clash wins; so does a task's first time.
        assert_eq!(
            kept(vec![s(1, "10:00", 60), s(2, "10:30", 60)]),
            [(1, at(10, 0), 60)]
        );
        assert_eq!(
            kept(vec![s(1, "10:00", 60), s(1, "17:00", 60)]),
            [(1, at(10, 0), 60)]
        );
        assert!(check(&day, json!({ "plan": [] })).is_err());
    }

    #[tokio::test]
    async fn gathers_the_day() {
        let pool = pool().await;
        let yesterday = date() - Days::new(1);
        let add = async |title: &str, d, start, min| {
            tasks::create_on(&pool, title, d, start, min, 0)
                .await
                .unwrap()
        };
        let open = add("open", date(), None, Some(45)).await;
        let missed = add("missed", yesterday, Some(at(10, 0) - 86400), None).await;
        add("dentist", date(), Some(at(16, 0)), None).await;
        let done = add("done", date(), None, None).await;
        tasks::toggle_done(&pool, done, at(8, 0)).await.unwrap();
        add("tomorrow", date() + Days::new(1), None, None).await;
        for (name, start) in [("Gym", "07:30"), ("Piano", "19:00")] {
            let e = routine::Edit {
                name: name.into(),
                color: "#ffb000".into(),
                weekdays: "tue".into(),
                start_time: start.into(),
                duration_min: 60,
                project_id: None,
                active: true,
            };
            routine::create(&pool, &e, 0).await.unwrap();
        }
        routine::set_skipped(&pool, 2, date(), true, 0)
            .await
            .unwrap();

        let range = DayRange::parse("06:00", "24:00").unwrap();
        let now = at(9, 2);
        let day = gather(&pool, range, date(), date(), now).await.unwrap();
        assert_eq!(day.from, at(9, 10), "a little after now");
        assert_eq!(day.to, at(24, 0));
        let mut ids: Vec<i64> = day.tasks.iter().map(|t| t.id).collect();
        ids.sort();
        assert_eq!(ids, [open, missed]);
        let fixed: Vec<_> = day
            .fixed
            .iter()
            .map(|f| (f.title.as_str(), f.start, f.end))
            .collect();
        assert_eq!(
            fixed,
            [
                ("Gym", at(7, 30), at(8, 30)),
                ("dentist", at(16, 0), at(16, 30))
            ],
            "the skipped block's time is free"
        );
        let p: Value = serde_json::from_str(&prompt(&day, now)).unwrap();
        assert_eq!(p["earliest_start"], "09:10");
        assert_eq!(p["latest_end"], "2026-03-11 00:00");
        assert_eq!(p["fixed"][1]["start"], "16:00");

        // Planned the night before: the whole day, and nothing carried over.
        let day = gather(&pool, range, date(), yesterday, at(21, 0) - 86400)
            .await
            .unwrap();
        assert_eq!(day.from, at(6, 0));
        assert_eq!(day.tasks.len(), 1);
    }

    #[tokio::test]
    async fn drafts_wait_until_settled() {
        let pool = pool().await;
        let tomorrow = date() + Days::new(1);
        let a = tasks::create_on(&pool, "a", date(), None, None, 0)
            .await
            .unwrap();
        let b = tasks::create_on(&pool, "b", tomorrow, None, None, 0)
            .await
            .unwrap();
        let draft = |task_id, start_at| Draft {
            task_id,
            start_at,
            duration_min: 30,
            reason: "why".into(),
        };
        let ids = async |d| -> Vec<i64> {
            let found = drafts(&pool, d, date()).await.unwrap();
            found.iter().map(|(d, _)| d.task_id).collect()
        };
        store(&pool, date(), date(), &[draft(a, at(10, 0))])
            .await
            .unwrap();
        store(&pool, tomorrow, date(), &[draft(b, at(10, 0) + 86400)])
            .await
            .unwrap();
        assert_eq!(ids(date()).await, [a], "planning tomorrow keeps today's");
        assert_eq!(ids(tomorrow).await, [b]);
        assert_eq!(
            tasks::get(&pool, a).await.unwrap().unwrap().scheduled_start,
            None
        );

        // Finished in the meantime: gone. Planning again replaces the rest.
        tasks::toggle_done(&pool, a, at(9, 0)).await.unwrap();
        assert!(ids(date()).await.is_empty());
        store(&pool, tomorrow, date(), &[]).await.unwrap();
        assert!(ids(tomorrow).await.is_empty());
    }
}
