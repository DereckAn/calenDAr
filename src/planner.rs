//! "Plan my day" (#58): the AI suggests a time for each of the day's tasks,
//! the server checks every suggestion, and the good ones wait as drafts
//! until I accept, edit or reject them on the day view. "Plan my week" and
//! "Plan my month" (#59) do the same with days for the week's tasks and weeks
//! for the month's goals. "Plan my day" also suggests when to re-study weak
//! topics (#74); accepting one creates a task.

use chrono::{Days, Local, NaiveDate, NaiveTime, TimeZone};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::SqlitePool;

use crate::{
    ai::Ai,
    calendar::{self, local_midnight, local_to_utc},
    mastery::{self, WeakTopic},
    plan_admin::weeks_of_month,
    routine,
    tasks::{self, Task, week_start},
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

/// What the AI plans with, and what its answer is checked against.
#[derive(Debug)]
struct Day {
    date: NaiveDate,
    /// Suggestions must fit between these (Unix seconds).
    from: i64,
    to: i64,
    fixed: Vec<Fixed>,
    all_day: Vec<String>,
    tasks: Vec<Task>,
    /// Weak topics to re-study. The AI gets them among the tasks, with the
    /// topic's id made negative.
    weak: Vec<WeakTopic>,
}

/// Why there are no suggestions.
#[derive(Debug)]
pub enum PlanError {
    NoKey,
    /// Nothing to plan, or no time left; says which.
    Nothing(&'static str),
    Ai(String),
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

pub fn restudy_title(topic: &str) -> String {
    format!("Re-study {topic}")
}

/// Weak topics without a re-study task that is open or on `date`.
// ponytail: found by title, so a renamed task doesn't count; give tasks a
// topic_id if that gets in the way.
async fn to_restudy(pool: &SqlitePool, date: NaiveDate, now: i64) -> sqlx::Result<Vec<WeakTopic>> {
    let mut weak = mastery::weak(pool, now).await?;
    if weak.is_empty() {
        return Ok(weak);
    }
    let planned: Vec<String> =
        sqlx::query_scalar("SELECT title FROM tasks WHERE status != 'done' OR horizon_date = ?")
            .bind(date.to_string())
            .fetch_all(pool)
            .await?;
    weak.retain(|w| !planned.contains(&restudy_title(&w.topic)));
    Ok(weak)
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
        weak: to_restudy(pool, date, now).await?,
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
Start on 5-minute marks. The reason is one short, plain sentence (at most 15 words) on why this time. \
A task with \"re_study\" is a study topic they keep getting wrong: give it 20 to 45 minutes, after what is overdue or due that day. \
Its reason (at most 25 words) says what to re-read, going by the missed cards and their sources.";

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

/// The day as the AI reads it; every time is local.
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
        })).chain(day.weak.iter().map(|w| json!({
            "id": -w.topic_id,
            "title": restudy_title(&w.topic),
            "re_study": { "success_rate": w.success_rate, "missed_cards": w.missed_cards },
        }))).collect::<Vec<_>>(),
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
        let known = day.tasks.iter().any(|t| t.id == s.task_id)
            || day.weak.iter().any(|w| -w.topic_id == s.task_id);
        let ok = known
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

/// Asks the AI to plan `date` (today or later) and stores the suggestions
/// that pass `check`, replacing that day's drafts. On an error the old drafts
/// stay.
pub async fn plan_day(
    pool: &SqlitePool,
    ai: Option<&Ai>,
    range: DayRange,
    date: NaiveDate,
    today: NaiveDate,
    now: i64,
) -> Result<(), PlanError> {
    let ai = ai.ok_or(PlanError::NoKey)?;
    let day = gather(pool, range, date, today, now).await?;
    if day.tasks.is_empty() && day.weak.is_empty() {
        return Err(PlanError::Nothing("Every task on this day has a time."));
    }
    if day.from >= day.to {
        return Err(PlanError::Nothing("There is no time left in this day."));
    }
    let answer = ai
        .json(SYSTEM, &prompt(&day, now), schema())
        .await
        .map_err(PlanError::Ai)?;
    let found = check(&day, answer).map_err(PlanError::Ai)?;
    if found.is_empty() {
        return Err(PlanError::Nothing(
            "The AI found no time that fits these tasks.",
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
    for table in ["plan_drafts", "study_drafts"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE date = ? OR date < ?"
        )))
        .bind(date.to_string())
        .bind(today.to_string())
        .execute(&mut *tx)
        .await?;
    }
    for d in found {
        // A negative id is a topic to re-study.
        sqlx::query(if d.task_id < 0 {
            "INSERT OR REPLACE INTO study_drafts (topic_id, date, start_at, duration_min, reason)
             VALUES (?, ?, ?, ?, ?)"
        } else {
            "INSERT OR REPLACE INTO plan_drafts (task_id, date, start_at, duration_min, reason)
             VALUES (?, ?, ?, ?, ?)"
        })
        .bind(d.task_id.abs())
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

/// A suggested time to re-study a weak topic (#74).
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct StudyDraft {
    pub topic_id: i64,
    pub start_at: i64,
    pub duration_min: i64,
    pub reason: String,
}

/// The day's re-study drafts with their topics, by start time. Leaves out
/// topics that recovered or got their session in the meantime.
pub async fn study_drafts(
    pool: &SqlitePool,
    date: NaiveDate,
    today: NaiveDate,
    now: i64,
) -> sqlx::Result<Vec<(StudyDraft, WeakTopic)>> {
    if date < today {
        return Ok(Vec::new());
    }
    let found: Vec<StudyDraft> = sqlx::query_as(
        "SELECT topic_id, start_at, duration_min, reason FROM study_drafts
         WHERE date = ? ORDER BY start_at, topic_id",
    )
    .bind(date.to_string())
    .fetch_all(pool)
    .await?;
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let weak = to_restudy(pool, date, now).await?;
    Ok(found
        .into_iter()
        .filter_map(|d| {
            let w = weak.iter().find(|w| w.topic_id == d.topic_id)?.clone();
            Some((d, w))
        })
        .collect())
}

/// Accepts a re-study draft: it becomes a task at the time I chose, with what
/// to re-read as its notes. Nothing happens when it's already settled.
pub async fn accept_study(
    pool: &SqlitePool,
    topic_id: i64,
    slot: &crate::plan_admin::Slot,
    now: i64,
) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    let draft: Option<(String, String)> = sqlx::query_as(
        "DELETE FROM study_drafts WHERE topic_id = ?
         RETURNING reason, (SELECT name FROM topics WHERE id = topic_id)",
    )
    .bind(topic_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((reason, topic)) = draft {
        sqlx::query(
            "INSERT INTO tasks (title, notes, horizon, horizon_date, scheduled_start,
                                duration_min, created_at)
             VALUES (?, ?, 'today', ?, ?, ?, ?)",
        )
        .bind(restudy_title(&topic))
        .bind(reason)
        .bind(slot.date.to_string())
        .bind(slot.start)
        .bind(slot.duration_min)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

pub async fn reject_study(pool: &SqlitePool, topic_id: i64) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM study_drafts WHERE topic_id = ?")
        .bind(topic_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Drops a task's drafts: rejected, or the task got its time or moved.
pub async fn drop_draft(pool: &SqlitePool, task_id: i64) -> sqlx::Result<()> {
    for table in ["plan_drafts", "move_drafts"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE task_id = ?"
        )))
        .bind(task_id)
        .execute(pool)
        .await?;
    }
    Ok(())
}

// ---------- plan my week / month (#59) ----------

/// Spreading a week's tasks over its days, or a month's goals over its weeks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Spread {
    /// The week's Monday.
    Week(NaiveDate),
    /// The month's first day.
    Month(NaiveDate),
}

/// A checked suggestion to move a task to a day or a week.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct MoveDraft {
    pub task_id: i64,
    /// The day, or the week's Monday.
    pub date: NaiveDate,
    pub reason: String,
}

/// A day or week a task can go to.
#[derive(Debug, Clone, PartialEq)]
struct Slot {
    date: NaiveDate,
    /// Minutes not taken yet.
    free_min: i64,
    /// Tasks already there.
    planned: Vec<String>,
}

impl Spread {
    /// The days or weeks (Mondays) that aren't over yet.
    pub fn slots(self, today: NaiveDate) -> Vec<NaiveDate> {
        match self {
            Spread::Week(monday) => (0..7)
                .map(|i| monday + Days::new(i))
                .filter(|d| *d >= today)
                .collect(),
            Spread::Month(first) => weeks_of_month(first)
                .into_iter()
                .filter(|m| *m + Days::new(6) >= today)
                .collect(),
        }
    }

    /// Its open tasks with no day or week yet. The current week and month
    /// also carry what earlier ones left.
    pub async fn waiting(self, pool: &SqlitePool, today: NaiveDate) -> sqlx::Result<Vec<Task>> {
        match self {
            Spread::Week(monday) => {
                tasks::unplaced(pool, "week", monday, monday == week_start(today)).await
            }
            Spread::Month(first) => {
                let current = Some(first) == tasks::horizon_date("month", today);
                tasks::unplaced(pool, "month", first, current).await
            }
        }
    }

    /// The horizon a task gets when it moves to one of the slots.
    fn target(self) -> &'static str {
        match self {
            Spread::Week(_) => "today",
            Spread::Month(_) => "week",
        }
    }
}

fn estimate(t: &Task) -> i64 {
    t.duration_min.unwrap_or(DEFAULT_MIN)
}

/// What's left of a day after its fixed items and its tasks without a time,
/// not counting the tasks in `skip`.
fn day_slot(day: &Day, skip: &[i64]) -> Slot {
    let mut free = (day.to - day.from).max(0);
    let mut until = day.from;
    // By start time; overlapping items count once.
    for f in &day.fixed {
        let (start, end) = (f.start.max(until), f.end.min(day.to));
        if end > start {
            free -= end - start;
            until = end;
        }
    }
    let loose: Vec<&Task> = day.tasks.iter().filter(|t| !skip.contains(&t.id)).collect();
    let scheduled = day.fixed.iter().filter(|f| f.kind == "scheduled task");
    Slot {
        date: day.date,
        free_min: (free / 60 - loose.iter().map(|t| estimate(t)).sum::<i64>()).max(0),
        planned: scheduled
            .map(|f| f.title.clone())
            .chain(loose.iter().map(|t| t.title.clone()))
            .collect(),
    }
}

async fn gather_slots(
    pool: &SqlitePool,
    range: DayRange,
    spread: Spread,
    tasks: &[Task],
    today: NaiveDate,
    now: i64,
) -> sqlx::Result<Vec<Slot>> {
    let mut skip: Vec<i64> = tasks.iter().map(|t| t.id).collect();
    let mut slots = Vec::new();
    for date in spread.slots(today) {
        let Spread::Month(_) = spread else {
            let day = gather(pool, range, date, today, now).await?;
            slots.push(day_slot(&day, &skip));
            continue;
        };
        // The week's own tasks count once, also when they're due on a day.
        let mut own = tasks::in_weeks(pool, date, date).await?;
        own.retain(|t| t.status != "done");
        skip.extend(own.iter().map(|t| t.id));
        let mut week = Slot {
            date,
            free_min: 0,
            planned: own.iter().map(|t| t.title.clone()).collect(),
        };
        for d in Spread::Week(date).slots(today) {
            let day = day_slot(&gather(pool, range, d, today, now).await?, &skip);
            week.free_min += day.free_min;
            week.planned.extend(day.planned);
        }
        week.free_min = (week.free_min - own.iter().map(estimate).sum::<i64>()).max(0);
        slots.push(week);
    }
    Ok(slots)
}

const SPREAD_SYSTEM: &str = "You plan one person's week or month. You get their open tasks and the slots \
they can go to: the days of a week, or the weeks of a month. Give each task one slot. \
Rules: use only the slots given, by their date, and suggest each task at most once, by its id; \
the estimates of the tasks you put in a slot must fit in its \"free_min\" (count 30 minutes for a task \
with no estimate, more if it is clearly bigger); a task with a deadline goes on or before it, with some room to spare. \
Overdue tasks and near deadlines come first. Spread the work evenly and leave slack instead of filling a slot; \
keep tasks of one project close together when that helps. \
If something doesn't fit, leave it out. The reason is one short, plain sentence (at most 15 words) on why this slot, \
without quoting minutes.";

fn spread_schema(slots: &[Slot]) -> Value {
    let dates: Vec<String> = slots.iter().map(|s| s.date.to_string()).collect();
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
                    "required": ["task_id", "slot", "reason"],
                    "properties": {
                        "task_id": { "type": "integer" },
                        "slot": { "type": "string", "enum": dates },
                        "reason": { "type": "string" }
                    }
                }
            }
        }
    })
}

fn spread_prompt(spread: Spread, slots: &[Slot], tasks: &[Task], today: NaiveDate) -> String {
    let slot_is = match spread {
        Spread::Week(_) => "one day",
        Spread::Month(_) => "one week, by its Monday",
    };
    json!({
        "today": today.format("%A %Y-%m-%d").to_string(),
        "a_slot_is": slot_is,
        "slots": slots.iter().map(|s| json!({
            "slot": s.date.to_string(),
            "weekday": s.date.format("%A").to_string(),
            "free_min": s.free_min,
            "already_planned": s.planned,
        })).collect::<Vec<_>>(),
        "tasks": tasks.iter().map(|t| json!({
            "id": t.id,
            "title": t.title,
            "project": t.project,
            "estimate_min": t.duration_min,
            "deadline": t.due_date,
            "overdue": t.is_overdue(today),
        })).collect::<Vec<_>>(),
    })
    .to_string()
}

#[derive(Deserialize)]
struct SpreadAnswer {
    suggestions: Vec<SpreadSuggestion>,
}

#[derive(Deserialize)]
struct SpreadSuggestion {
    task_id: i64,
    slot: String,
    reason: String,
}

/// Keeps the suggestions that hold up: a task that was asked about (once), a
/// slot that was offered and still has room for it, and not after its deadline
/// when an earlier slot would make it. By date.
fn check_spread(slots: &[Slot], tasks: &[Task], answer: Value) -> Result<Vec<MoveDraft>, String> {
    let answer: SpreadAnswer =
        serde_json::from_value(answer).map_err(|e| format!("answer has the wrong shape: {e}"))?;
    let mut free: Vec<i64> = slots.iter().map(|s| s.free_min).collect();
    let mut kept: Vec<MoveDraft> = Vec::new();
    for s in answer.suggestions {
        let Some(t) = tasks.iter().find(|t| t.id == s.task_id) else {
            continue;
        };
        let Some(i) = slots.iter().position(|o| o.date.to_string() == s.slot) else {
            continue;
        };
        let due: Option<NaiveDate> = t.due_date.as_deref().and_then(|d| d.parse().ok());
        let late = due.is_some_and(|due| slots[i].date > due && slots[0].date <= due);
        if late || estimate(t) > free[i] || kept.iter().any(|d| d.task_id == t.id) {
            continue;
        }
        free[i] -= estimate(t);
        kept.push(MoveDraft {
            task_id: t.id,
            date: slots[i].date,
            reason: s.reason.trim().chars().take(REASON_MAX).collect(),
        });
    }
    kept.sort_by_key(|d| d.date);
    Ok(kept)
}

/// Asks the AI to spread a week's or month's waiting tasks and stores the
/// suggestions that pass `check_spread`, replacing those tasks' drafts. On an
/// error the old drafts stay.
pub async fn plan_spread(
    pool: &SqlitePool,
    ai: Option<&Ai>,
    range: DayRange,
    spread: Spread,
    today: NaiveDate,
    now: i64,
) -> Result<(), PlanError> {
    let ai = ai.ok_or(PlanError::NoKey)?;
    let tasks = spread.waiting(pool, today).await?;
    if tasks.is_empty() {
        return Err(PlanError::Nothing(match spread {
            Spread::Week(_) => "No tasks are waiting for a day.",
            Spread::Month(_) => "No goals are waiting for a week.",
        }));
    }
    let slots = gather_slots(pool, range, spread, &tasks, today, now).await?;
    if slots.iter().all(|s| s.free_min == 0) {
        return Err(PlanError::Nothing("There is no free time left."));
    }
    let answer = ai
        .json(
            SPREAD_SYSTEM,
            &spread_prompt(spread, &slots, &tasks, today),
            spread_schema(&slots),
        )
        .await
        .map_err(PlanError::Ai)?;
    let found = check_spread(&slots, &tasks, answer).map_err(PlanError::Ai)?;
    if found.is_empty() {
        return Err(PlanError::Nothing(
            "The AI found no place that fits these tasks.",
        ));
    }
    store_moves(pool, spread, &tasks, &found).await?;
    Ok(())
}

async fn store_moves(
    pool: &SqlitePool,
    spread: Spread,
    tasks: &[Task],
    found: &[MoveDraft],
) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    for t in tasks {
        sqlx::query("DELETE FROM move_drafts WHERE task_id = ?")
            .bind(t.id)
            .execute(&mut *tx)
            .await?;
    }
    for d in found {
        sqlx::query("INSERT INTO move_drafts (task_id, horizon, date, reason) VALUES (?, ?, ?, ?)")
            .bind(d.task_id)
            .bind(spread.target())
            .bind(d.date.to_string())
            .bind(&d.reason)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await
}

/// The drafts for `waiting` (see `Spread::waiting`), by date. Leaves out days
/// and weeks that are over.
pub async fn move_drafts(
    pool: &SqlitePool,
    spread: Spread,
    waiting: &[Task],
    today: NaiveDate,
) -> sqlx::Result<Vec<(MoveDraft, Task)>> {
    let slots = spread.slots(today);
    let found: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT task_id, date, reason FROM move_drafts WHERE horizon = ? ORDER BY date, task_id",
    )
    .bind(spread.target())
    .fetch_all(pool)
    .await?;
    Ok(found
        .into_iter()
        .filter_map(|(task_id, date, reason)| {
            let date = date.parse().ok().filter(|d| slots.contains(d))?;
            let t = waiting.iter().find(|t| t.id == task_id)?.clone();
            Some((
                MoveDraft {
                    task_id,
                    date,
                    reason,
                },
                t,
            ))
        })
        .collect())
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
            weak: vec![],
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
    async fn weak_topics_get_a_session() {
        let pool = pool().await;
        let now = at(9, 0);
        // Three missed cards make topic 1 weak.
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO topics (id, name, created_at) VALUES (1, 'Rust', 0);
             INSERT INTO cards (id, topic_id, question, answer, source, due, created_at)
                VALUES (1, 1, 'Q1', 'A', 'Book ch. 4', 0, 0), (2, 1, 'Q2', 'A', '', 0, 0),
                       (3, 1, 'Q3', 'A', '', 0, 0);
             INSERT INTO review_log (card_id, rating, reviewed_at)
                VALUES (1, 1, {now}), (2, 1, {now}), (3, 1, {now});"
        )))
        .execute(&pool)
        .await
        .unwrap();
        let range = DayRange::parse("06:00", "23:00").unwrap();
        let day = async || gather(&pool, range, date(), date(), now).await.unwrap();
        let d = day().await;
        let p: Value = serde_json::from_str(&prompt(&d, now)).unwrap();
        assert_eq!(p["tasks"][0]["id"], -1);
        assert_eq!(p["tasks"][0]["title"], "Re-study Rust");
        assert!(p["tasks"].to_string().contains("Book ch. 4"));

        // Its suggestion is stored, and changes nothing until I accept it.
        let found = check(
            &d,
            json!({ "suggestions": [s(-1, "10:00", 30), s(-2, "11:00", 30)] }),
        );
        store(&pool, date(), date(), &found.unwrap()).await.unwrap();
        let waiting = async || {
            let found = study_drafts(&pool, date(), date(), now).await.unwrap();
            found.len()
        };
        assert_eq!(waiting().await, 1);
        let slot = crate::plan_admin::Slot {
            date: date(),
            start: Some(at(18, 0)),
            duration_min: Some(40),
        };
        // A second tap adds no second task.
        for _ in 0..2 {
            accept_study(&pool, 1, &slot, now).await.unwrap();
        }
        let tasks = tasks::scheduled_on(&pool, date()).await.unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(
            (tasks[0].title.as_str(), tasks[0].notes.as_str()),
            ("Re-study Rust", "why")
        );
        assert_eq!(
            (tasks[0].scheduled_start, tasks[0].duration_min),
            (Some(at(18, 0)), Some(40))
        );
        // Not suggested again that day, even when done; the next day it is.
        assert!(day().await.weak.is_empty());
        tasks::toggle_done(&pool, tasks[0].id, now).await.unwrap();
        assert!(day().await.weak.is_empty());
        let next = date() + Days::new(1);
        assert_eq!(to_restudy(&pool, next, now + 86400).await.unwrap().len(), 1);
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

    #[tokio::test]
    async fn spread_drops_bad_suggestions() {
        let pool = pool().await;
        let monday = week_start(date()); // 2026-03-09
        for (title, min, due) in [
            ("a", Some(60), None),
            ("b", Some(90), Some("2026-03-11")),
            ("c", None, Some("2026-03-01")),
        ] {
            let id = tasks::create(&pool, title, "week", monday, 0)
                .await
                .unwrap();
            sqlx::query("UPDATE tasks SET duration_min = ?, due_date = ? WHERE id = ?")
                .bind(min)
                .bind(due)
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        }
        let all = Spread::Week(monday).waiting(&pool, date()).await.unwrap();
        assert_eq!(all.len(), 3);
        // Tuesday to Sunday, 100 free minutes a day.
        let slots: Vec<Slot> = Spread::Week(monday)
            .slots(date())
            .into_iter()
            .map(|date| Slot {
                date,
                free_min: 100,
                planned: vec![],
            })
            .collect();
        assert_eq!(slots.len(), 6);
        let s = |id: i64, slot: &str| json!({ "task_id": id, "slot": slot, "reason": " why " });
        let kept = |v: Vec<Value>| -> Vec<(i64, String)> {
            check_spread(&slots, &all, json!({ "suggestions": v }))
                .unwrap()
                .into_iter()
                .map(|d| (d.task_id, d.date.to_string()))
                .collect()
        };
        assert_eq!(
            kept(vec![
                s(1, "2026-03-15"),
                s(2, "2026-03-11"),
                s(3, "2026-03-10")
            ]),
            [
                (3, "2026-03-10".to_string()), // overdue: any day is late
                (2, "2026-03-11".to_string()), // on its deadline
                (1, "2026-03-15".to_string()),
            ]
        );
        for (why, bad) in [
            ("unknown task", s(9, "2026-03-10")),
            ("a day that's over", s(1, "2026-03-09")),
            ("next week", s(1, "2026-03-16")),
            ("not a date", s(1, "Tuesday")),
            ("after its deadline", s(2, "2026-03-12")),
        ] {
            assert!(kept(vec![bad]).is_empty(), "{why}");
        }
        // The first one takes the room; a task gets one day.
        assert_eq!(kept(vec![s(1, "2026-03-10"), s(2, "2026-03-10")]).len(), 1);
        assert_eq!(kept(vec![s(1, "2026-03-10"), s(1, "2026-03-11")]).len(), 1);
        assert_eq!(kept(vec![s(1, "2026-03-10"), s(3, "2026-03-10")]).len(), 2);
        assert!(check_spread(&slots, &all, json!({})).is_err());

        // Stored drafts show until their day is over or the task moved.
        let found = check_spread(
            &slots,
            &all,
            json!({ "suggestions": [s(1, "2026-03-10"), s(2, "2026-03-11")] }),
        )
        .unwrap();
        let spread = Spread::Week(monday);
        store_moves(&pool, spread, &all, &found).await.unwrap();
        let ids = async |today| -> Vec<i64> {
            let waiting = spread.waiting(&pool, today).await.unwrap();
            let found = move_drafts(&pool, spread, &waiting, today).await.unwrap();
            found.iter().map(|(d, _)| d.task_id).collect()
        };
        assert_eq!(ids(date()).await, [1, 2]);
        assert_eq!(ids(date() + Days::new(1)).await, [2]);
        tasks::move_to(&pool, 2, tasks::Target::Day(date()))
            .await
            .unwrap();
        assert_eq!(ids(date()).await, [1]);
        drop_draft(&pool, 1).await.unwrap();
        assert!(ids(date()).await.is_empty());
    }

    #[tokio::test]
    async fn slots_know_how_full_they_are() {
        let pool = pool().await;
        let monday = week_start(date());
        let wednesday = date() + Days::new(1);
        // Every day: 09:00-10:00. Wednesday also has a task over half of it,
        // to 10:30, and an hour of tasks without a time.
        let e = routine::Edit {
            name: "Gym".into(),
            color: "#ffb000".into(),
            weekdays: routine::DAYS.join(","),
            start_time: "09:00".into(),
            duration_min: 60,
            project_id: None,
            active: true,
        };
        routine::create(&pool, &e, 0).await.unwrap();
        let half_past = at_minute(wednesday, 9 * 60 + 30);
        tasks::create_on(&pool, "call", wednesday, Some(half_past), Some(60), 0)
            .await
            .unwrap();
        tasks::create_on(&pool, "loose", wednesday, None, Some(60), 0)
            .await
            .unwrap();
        // The task being planned is due that day: not counted twice.
        let id = tasks::create(&pool, "week task", "week", monday, 0)
            .await
            .unwrap();
        sqlx::query("UPDATE tasks SET due_date = ?, duration_min = 45 WHERE id = ?")
            .bind(wednesday.to_string())
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();

        let range = DayRange::parse("08:00", "18:00").unwrap();
        let now = at(12, 55); // Tuesday; plans from 13:00
        let week = Spread::Week(monday);
        let waiting = week.waiting(&pool, date()).await.unwrap();
        let slots = gather_slots(&pool, range, week, &waiting, date(), now)
            .await
            .unwrap();
        let free: Vec<i64> = slots.iter().map(|s| s.free_min).collect();
        assert_eq!(free, [300, 450, 540, 540, 540, 540]);
        assert_eq!(slots[1].planned, ["call", "loose"]);

        // Month: this week's days that are left, less its own task, once.
        let month = Spread::Month("2026-03-01".parse().unwrap());
        let slots = gather_slots(&pool, range, month, &[], date(), now)
            .await
            .unwrap();
        assert_eq!(slots[0].date, monday, "earlier weeks are over");
        assert_eq!(slots[0].free_min, 300 + 450 + 4 * 540 - 45);
        assert_eq!(slots[1].free_min, 7 * 540);
        assert_eq!(slots.len(), 4);
    }
}
